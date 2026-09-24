//! The GitHub issue poller: requests in through the service, answers out as
//! comments when the binding asks for them (`docs/github-issues.md`).
//!
//! GitHub itself is the queue. A request that cannot run yet is left
//! unhandled and met again on the next poll, so nothing waits in memory.

use super::host::{Host, unix_now};
use crate::hub::Hub;
use anyhow::{Context, Result, bail};
use ginka_core::Paths;
use ginka_core::connector::decide::RateLimiter;
use ginka_core::connector::fold::{Outbound, TurnState};
use ginka_core::connector::github::{
    self, Ask, Comment, CommentDecision, GithubBinding, GithubSettings, Issue, IssueEvent,
    IssueTrigger, is_repo,
};
use ginka_core::connector::text::Control;
use ginka_core::connector::{ConnectorControl, ConnectorsSettings, GITHUB, ledger};
use ginka_core::service::{EventSink, Service};
use ginka_core::settings::DaemonSettings;
use ginka_protocol::SessionId;
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{ConnectorState, Session, TranscriptPayload};
use ginka_protocol::rpc::{Request, Response};
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long one `gh` call may take before it is killed.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// What the poller asks of GitHub, small enough to script in a test.
pub trait GithubApi: Send + Sync + 'static {
    /// Open issues carrying a label, the most recently updated first.
    fn labelled(&self, repo: &str, label: &str) -> Result<Vec<Issue>>;
    /// Open issues, the newest first.
    fn newest(&self, repo: &str) -> Result<Vec<Issue>>;
    fn issue(&self, repo: &str, number: u64) -> Result<Issue>;
    fn events(&self, repo: &str, number: u64) -> Result<Vec<IssueEvent>>;
    /// Comments updated at or after `since`, the oldest first.
    fn comments(&self, repo: &str, since: &str) -> Result<Vec<Comment>>;
    fn post(&self, repo: &str, number: u64, body: &str) -> Result<()>;
    /// Whether the repository can be read at all.
    fn check(&self, repo: &str) -> Result<()>;
}

/// GitHub through the user's own `gh`, which holds the credentials.
pub struct GhCli;

impl GhCli {
    fn run(args: &[&str], input: Option<String>) -> Result<Vec<u8>> {
        let mut child = Command::new("gh")
            .arg("api")
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running gh: the GitHub CLI is what the issue trigger reads GitHub with")?;
        if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
            stdin.write_all(input.as_bytes())?;
        }
        // Drained on their own threads: a full pipe would stall the child.
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let stdout = drain(child.stdout.take().map(|pipe| Box::new(pipe) as _));
        let stderr = drain(child.stderr.take().map(|pipe| Box::new(pipe) as _));
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() > CALL_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                bail!("gh did not answer within {}s", CALL_TIMEOUT.as_secs());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let stdout = stdout.join().unwrap_or_default();
        let stderr = stderr.join().unwrap_or_default();
        if !status.success() {
            let said = String::from_utf8_lossy(&stderr);
            let line = said.trim().lines().next().unwrap_or("failed");
            bail!("gh: {}", line.trim_start_matches("gh: "));
        }
        Ok(stdout)
    }

    fn get<T: DeserializeOwned>(path: &str, fields: &[String]) -> Result<T> {
        let mut args = vec!["--method", "GET", path];
        for field in fields {
            args.extend(["-f", field]);
        }
        serde_json::from_slice(&Self::run(&args, None)?)
            .with_context(|| format!("reading GitHub's answer to {path}"))
    }
}

fn fields(pairs: &[(&str, &str)]) -> Vec<String> {
    pairs.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

impl GithubApi for GhCli {
    fn labelled(&self, repo: &str, label: &str) -> Result<Vec<Issue>> {
        Self::get(
            &format!("repos/{repo}/issues"),
            &fields(&[
                ("state", "open"),
                ("labels", label),
                ("sort", "updated"),
                ("per_page", "100"),
            ]),
        )
    }

    fn newest(&self, repo: &str) -> Result<Vec<Issue>> {
        Self::get(
            &format!("repos/{repo}/issues"),
            &fields(&[("state", "open"), ("sort", "created"), ("per_page", "100")]),
        )
    }

    fn issue(&self, repo: &str, number: u64) -> Result<Issue> {
        Self::get(&format!("repos/{repo}/issues/{number}"), &[])
    }

    fn events(&self, repo: &str, number: u64) -> Result<Vec<IssueEvent>> {
        // Oldest first with no way to reverse it, so every page is read: the
        // label that matters is the last one.
        let path = format!("repos/{repo}/issues/{number}/events?per_page=100");
        let pages: Vec<Vec<IssueEvent>> =
            serde_json::from_slice(&Self::run(&["--paginate", "--slurp", &path], None)?)
                .context("reading an issue's history")?;
        Ok(pages.into_iter().flatten().collect())
    }

    fn comments(&self, repo: &str, since: &str) -> Result<Vec<Comment>> {
        Self::get(
            &format!("repos/{repo}/issues/comments"),
            &fields(&[
                ("since", since),
                ("sort", "updated"),
                ("direction", "asc"),
                ("per_page", "100"),
            ]),
        )
    }

    fn post(&self, repo: &str, number: u64, body: &str) -> Result<()> {
        let path = format!("repos/{repo}/issues/{number}/comments");
        let input = serde_json::json!({ "body": body }).to_string();
        Self::run(&["--method", "POST", &path, "--input", "-"], Some(input)).map(drop)
    }

    fn check(&self, repo: &str) -> Result<()> {
        Self::get::<serde_json::Value>(&format!("repos/{repo}"), &[]).map(drop)
    }
}

/// A turn whose answer goes back to an issue.
struct Follow {
    repo: String,
    issue: u64,
    agent: String,
    turn: TurnState,
}

#[derive(Default)]
struct Status {
    /// When the current run of successful polls began.
    since: Option<i64>,
    poll_error: Option<String>,
    /// A request that could not be acted on, kept until one can.
    act_error: Option<String>,
}

/// What became of a request.
enum Outcome {
    Handled,
    /// It cannot run yet; the next poll meets it again.
    Later,
}

struct Inner {
    settings: Mutex<GithubSettings>,
    /// Woken when the settings change, so a change does not wait out a poll.
    changed: Condvar,
    api: Box<dyn GithubApi>,
    hub: Arc<Hub>,
    host: Host,
    conn: ledger::Ledger,
    /// Locked before the service, never while holding it.
    following: Mutex<HashMap<SessionId, Follow>>,
    limiter: Mutex<RateLimiter>,
    status: Mutex<Status>,
    /// Labelled issues whose history did not grant anything, by when they
    /// were last updated: without this each would cost a request every poll.
    refused: Mutex<HashMap<(String, u64), String>>,
}

/// The GitHub issue trigger as the daemon holds it.
pub struct GithubConnector {
    inner: Arc<Inner>,
}

impl GithubConnector {
    /// Start polling. A connector that is off or misconfigured is still
    /// hosted, so `ginka github status` can say why it does nothing.
    pub fn start(
        paths: &Paths,
        settings: &DaemonSettings,
        hub: Arc<Hub>,
        service: Arc<Mutex<Service>>,
    ) -> Result<Arc<Self>> {
        let conn = ledger::Ledger::open(&paths.database())?;
        let settings = settings.connectors.github.clone().unwrap_or_default();
        let inner = Inner::new(settings, Box::new(GhCli), hub, service, conn);
        inner.clone().run();
        Ok(Arc::new(Self { inner }))
    }
}

impl ConnectorControl for GithubConnector {
    fn id(&self) -> &'static str {
        GITHUB
    }

    fn state(&self) -> ConnectorState {
        self.inner.state()
    }

    fn reload(&self, settings: &ConnectorsSettings) {
        *self.inner.settings.lock().unwrap() = settings.github.clone().unwrap_or_default();
        // Someone refused a moment ago may be allowed now.
        self.inner.refused.lock().unwrap().clear();
        self.inner.changed.notify_all();
    }

    fn test(&self, repo: &str) -> Result<()> {
        if !is_repo(repo) {
            bail!("{repo} is not owner/name");
        }
        self.inner.api.check(repo)
    }
}

impl Inner {
    fn new(
        settings: GithubSettings,
        api: Box<dyn GithubApi>,
        hub: Arc<Hub>,
        service: Arc<Mutex<Service>>,
        conn: ledger::Ledger,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings: Mutex::new(settings),
            changed: Condvar::new(),
            api,
            hub,
            host: Host::new(service),
            conn,
            following: Mutex::default(),
            limiter: Mutex::default(),
            status: Mutex::default(),
            refused: Mutex::default(),
        })
    }

    fn run(self: Arc<Self>) {
        let events = self.hub.subscribe();
        let inner = self.clone();
        smol::spawn(async move {
            while let Some(entry) = events.next().await {
                // Most events are another session's tokens.
                if inner.following.lock().unwrap().is_empty() {
                    continue;
                }
                let inner = inner.clone();
                smol::unblock(move || inner.on_daemon_event(entry.event)).await;
            }
        })
        .detach();
        std::thread::Builder::new()
            .name("ginka-github".into())
            .spawn(move || {
                let mut redelivered = false;
                loop {
                    let settings = self.settings.lock().unwrap().clone();
                    if settings.enabled && settings.validate().is_empty() {
                        if !redelivered {
                            self.redeliver(&settings);
                            redelivered = true;
                        }
                        self.poll(&settings, &iso_now());
                    }
                    let guard = self.settings.lock().unwrap();
                    if *guard == settings {
                        let wait =
                            Duration::from_secs(settings.poll_secs.max(github::MIN_POLL_SECS));
                        let _ = self.changed.wait_timeout(guard, wait);
                    }
                }
            })
            .expect("a thread for the github poller");
    }

    fn state(&self) -> ConnectorState {
        let settings = self.settings.lock().unwrap().clone();
        let problems = settings.validate();
        let status = self.status.lock().unwrap();
        let running = settings.enabled && problems.is_empty();
        ConnectorState {
            id: GITHUB.to_string(),
            enabled: settings.enabled,
            connected: running && status.since.is_some(),
            since: status.since.filter(|_| running),
            last_error: if !problems.is_empty() {
                Some(problems.join("; "))
            } else if settings.allowed_users.is_empty() {
                Some("allowed_users is empty, so nobody can start an agent".to_string())
            } else {
                status
                    .poll_error
                    .clone()
                    .or_else(|| status.act_error.clone())
            },
            bindings: settings.bindings.iter().map(|b| b.to_wire()).collect(),
        }
    }

    // -- inbound -----------------------------------------------------------

    /// Look at every repository once.
    fn poll(&self, settings: &GithubSettings, now: &str) {
        let before = self.state();
        let mut failed = None;
        for binding in &settings.bindings {
            if let Err(error) = self.poll_repo(binding, settings, now) {
                tracing::warn!(repo = binding.repo, %error, "could not poll github");
                failed = Some(format!("{}: {error}", binding.repo));
            }
        }
        {
            let mut status = self.status.lock().unwrap();
            if failed.is_some() {
                status.since = None;
            } else if status.since.is_none() {
                status.since = Some(unix_now());
            }
            status.poll_error = failed;
        }
        let state = self.state();
        if state != before {
            self.hub.emit(DaemonEvent::ConnectorStateChanged { state });
        }
    }

    fn poll_repo(
        &self,
        binding: &GithubBinding,
        settings: &GithubSettings,
        now: &str,
    ) -> Result<()> {
        let repo = &binding.repo;
        let Some(at) = self.conn.with(|conn| ledger::cursor(conn, GITHUB, repo))? else {
            // Nothing from before this moment counts.
            return self
                .conn
                .with(|conn| ledger::set_cursor(conn, GITHUB, repo, now));
        };

        let mut issues = match binding.trigger {
            IssueTrigger::Label => self.api.labelled(repo, &binding.label)?,
            IssueTrigger::Opened => self.api.newest(repo)?,
        };
        issues.sort_by_key(|issue| issue.number);
        for issue in issues {
            let ask = match binding.trigger {
                IssueTrigger::Opened => github::opened(&issue, settings, &at.baseline),
                IssueTrigger::Label => self.label_ask(binding, &issue, settings, &at.baseline)?,
            };
            let Some(ask) = ask else { continue };
            if self.seen(repo, &ask.key)? {
                continue;
            }
            // One session per issue: a label on one already answered is not
            // a second request.
            if self.session_on(binding, issue.number)?.is_some() {
                self.mark(repo, &ask.key)?;
                continue;
            }
            self.attempt(binding, settings, &ask, |inner| {
                inner.start(binding, settings, &issue, &ask)
            })?;
        }

        let comments = self.api.comments(repo, &at.cursor)?;
        let mut next = at.cursor.clone();
        let mut held: Option<String> = None;
        let mut held_issues = HashSet::new();
        for comment in &comments {
            next = next.max(comment.updated_at.clone());
            let Some(number) = comment.issue() else {
                continue;
            };
            let outcome = match github::comment(comment, settings, &at.baseline) {
                CommentDecision::Ignore => continue,
                CommentDecision::Control { key, command } => {
                    if !self.seen(repo, &key)? {
                        self.mark(repo, &key)?;
                        let done = self.control(binding, number, command);
                        self.note_act(binding, done);
                    }
                    continue;
                }
                CommentDecision::Ask(ask) => {
                    if self.seen(repo, &ask.key)? {
                        continue;
                    }
                    // Requests on one issue run in the order they were made.
                    if held_issues.contains(&number) {
                        continue;
                    }
                    match self.session_on(binding, number)? {
                        Some(session) => self.attempt(binding, settings, &ask, |inner| {
                            inner.carry_on(binding, settings, number, &session, &ask)
                        })?,
                        None => {
                            let issue = self.api.issue(repo, number)?;
                            if !issue.is_open_issue() {
                                self.mark(repo, &ask.key)?;
                                continue;
                            }
                            self.attempt(binding, settings, &ask, |inner| {
                                inner.start(binding, settings, &issue, &ask)
                            })?
                        }
                    }
                }
            };
            if matches!(outcome, Outcome::Later) {
                held_issues.insert(number);
                held.get_or_insert_with(|| comment.updated_at.clone());
            }
        }
        // Never past a request that is still waiting.
        let next = held.unwrap_or(next);
        if next != at.cursor {
            self.conn
                .with(|conn| ledger::set_cursor(conn, GITHUB, repo, &next))?;
        }
        Ok(())
    }

    fn label_ask(
        &self,
        binding: &GithubBinding,
        issue: &Issue,
        settings: &GithubSettings,
        baseline: &str,
    ) -> Result<Option<Ask>> {
        // Any change to an issue, a label included, moves `updated_at`. One
        // not touched since the baseline cannot have been labelled since.
        if !issue.is_open_issue() || issue.updated_at.as_str() < baseline {
            return Ok(None);
        }
        let key = (binding.repo.clone(), issue.number);
        if self.refused.lock().unwrap().get(&key) == Some(&issue.updated_at) {
            return Ok(None);
        }
        let events = self.api.events(&binding.repo, issue.number)?;
        let ask = github::labelled(issue, &binding.label, &events, settings, baseline);
        let settled = match &ask {
            None => true,
            Some(ask) => self.seen(&binding.repo, &ask.key)?,
        };
        if settled {
            self.refused
                .lock()
                .unwrap()
                .insert(key, issue.updated_at.clone());
        }
        Ok(ask)
    }

    /// Act on a request and remember it, unless it has to wait.
    ///
    /// Remembered even when it failed: retrying every minute would repeat
    /// whatever half of it worked. The failure stays in the status.
    fn attempt(
        &self,
        binding: &GithubBinding,
        settings: &GithubSettings,
        ask: &Ask,
        act: impl FnOnce(&Self) -> Result<Outcome>,
    ) -> Result<Outcome> {
        let result = act(self);
        if let Ok(Outcome::Later) = result {
            tracing::debug!(
                repo = binding.repo,
                key = ask.key,
                budget = settings.turns_per_hour,
                "a github request waits"
            );
            return Ok(Outcome::Later);
        }
        self.mark(&binding.repo, &ask.key)?;
        self.note_act(binding, result.map(drop));
        Ok(Outcome::Handled)
    }

    fn note_act(&self, binding: &GithubBinding, result: Result<()>) {
        self.status.lock().unwrap().act_error = result.err().map(|error| {
            tracing::warn!(repo = binding.repo, %error, "could not act on a github request");
            format!("{}: {error}", binding.repo)
        });
    }

    fn start(
        &self,
        binding: &GithubBinding,
        settings: &GithubSettings,
        issue: &Issue,
        ask: &Ask,
    ) -> Result<Outcome> {
        let live = self
            .host
            .sessions(None)?
            .iter()
            .filter(|session| session.is_live())
            .filter(|session| {
                session.origin.as_ref().is_some_and(|origin| {
                    origin.connector == GITHUB && origin.channel == binding.repo
                })
            })
            .count();
        if live >= binding.max_concurrent as usize || !self.admit(&ask.by, settings) {
            return Ok(Outcome::Later);
        }
        let workspace = self.host.workspace_in(
            &binding.project,
            binding.worktree,
            &format!("issue-{}", issue.number),
        )?;
        // Held across the start: a quick agent's first events would
        // otherwise arrive before anyone follows it.
        let mut following = self.following.lock().unwrap();
        let session = match self.host.ask(Request::StartSession {
            workspace,
            agent: binding.agent.clone(),
            prompt: github::start_prompt(binding, issue, ask),
            model: binding.model.clone(),
            reasoning_effort: None,
            service_tier: None,
            account: binding.account.clone(),
            access_mode: Some(binding.access_mode),
            origin: Some(binding.origin(issue.number)),
        })? {
            Response::Session { session } => session,
            other => bail!("unexpected answer to a start: {other:?}"),
        };
        if binding.reply {
            following.insert(session.id, follow(binding, issue.number, &session.agent));
        }
        Ok(Outcome::Handled)
    }

    fn carry_on(
        &self,
        binding: &GithubBinding,
        settings: &GithubSettings,
        issue: u64,
        session: &Session,
        ask: &Ask,
    ) -> Result<Outcome> {
        // A turn already running may have been asked for in the window, and
        // its answer is not the issue's to see.
        if session.is_live() || !self.admit(&ask.by, settings) {
            return Ok(Outcome::Later);
        }
        let mut following = self.following.lock().unwrap();
        self.host.ask(Request::SendMessage {
            session: session.id.clone(),
            text: github::continue_prompt(binding, issue, ask),
        })?;
        if binding.reply {
            following.insert(session.id.clone(), follow(binding, issue, &session.agent));
        }
        Ok(Outcome::Handled)
    }

    fn control(&self, binding: &GithubBinding, issue: u64, command: Control) -> Result<()> {
        let Some(session) = self.session_on(binding, issue)? else {
            return Ok(());
        };
        match command {
            Control::Stop if session.is_live() => self
                .host
                .ask(Request::CancelSession {
                    session: session.id,
                })
                .map(drop),
            Control::New => {
                self.following.lock().unwrap().remove(&session.id);
                self.host
                    .ask(Request::CloseSessionOrigin {
                        session: session.id,
                    })
                    .map(drop)
            }
            Control::Status if binding.reply => self.api.post(
                &binding.repo,
                issue,
                &github::comment_body(
                    &format!("The session is {}.", session.state.as_str()),
                    &session.agent,
                ),
            ),
            Control::Stop | Control::Status => Ok(()),
        }
    }

    fn session_on(&self, binding: &GithubBinding, issue: u64) -> Result<Option<Session>> {
        Ok(self
            .host
            .sessions(Some(binding.origin(issue)))?
            .into_iter()
            .next())
    }

    fn admit(&self, login: &str, settings: &GithubSettings) -> bool {
        self.limiter.lock().unwrap().admit(
            &login.to_ascii_lowercase(),
            unix_now(),
            settings.turns_per_hour,
        )
    }

    fn seen(&self, repo: &str, key: &str) -> Result<bool> {
        self.conn.with(|conn| ledger::seen(conn, GITHUB, repo, key))
    }

    fn mark(&self, repo: &str, key: &str) -> Result<()> {
        self.conn
            .with(|conn| ledger::mark_seen(conn, GITHUB, repo, key, unix_now()))
            .map(drop)
    }

    // -- outbound ----------------------------------------------------------

    fn on_daemon_event(&self, event: DaemonEvent) {
        let (session, outs) = {
            let mut following = self.following.lock().unwrap();
            match event {
                DaemonEvent::SessionEvent { session, entry } => {
                    let (TranscriptPayload::Agent { event }, Some(follow)) =
                        (entry.payload, following.get_mut(&session))
                    else {
                        return;
                    };
                    let outs = follow.turn.on_event(&event, unix_now());
                    (session, outs)
                }
                DaemonEvent::SessionStateChanged { session, state } => {
                    let Some(follow) = following.get_mut(&session) else {
                        return;
                    };
                    (session, follow.turn.on_state(state, None))
                }
                _ => return,
            }
        };
        for out in outs {
            self.deliver(&session, &out);
        }
        let mut following = self.following.lock().unwrap();
        if following
            .get(&session)
            .is_some_and(|follow| follow.turn.is_done())
        {
            following.remove(&session);
        }
    }

    fn deliver(&self, session: &SessionId, out: &Outbound) {
        // An error or a question can hold local paths and an issue may be
        // public, so those are said without their details.
        let text = match out {
            Outbound::Reply { markdown } => markdown.as_str(),
            Outbound::Note { .. } => "The turn did not finish. The details are in Ginka.",
            Outbound::Question { .. } => "The agent has a question. It can be answered in Ginka.",
            _ => return,
        };
        let (repo, issue, body) = {
            let following = self.following.lock().unwrap();
            let Some(follow) = following.get(session) else {
                return;
            };
            (
                follow.repo.clone(),
                follow.issue,
                github::comment_body(text, &follow.agent),
            )
        };
        let row = self.conn.with(|conn| {
            ledger::record(conn, GITHUB, &repo, &issue.to_string(), &body, unix_now()).ok()
        });
        match self.api.post(&repo, issue, &body) {
            Ok(()) => {
                if let Some(id) = row {
                    self.conn
                        .with(|conn| ledger::delivered(conn, id, unix_now()).ok());
                }
            }
            Err(error) => {
                tracing::warn!(%error, repo, issue, "could not comment on an issue");
                self.status.lock().unwrap().act_error =
                    Some(format!("{repo}#{issue}: could not comment: {error}"));
            }
        }
    }

    /// Post what an earlier daemon run owed, where answers are still wanted.
    fn redeliver(&self, settings: &GithubSettings) {
        let owed = self.conn.with(|conn| {
            let _ = ledger::prune_deliveries(conn, unix_now());
            ledger::undelivered(conn, GITHUB, unix_now()).unwrap_or_default()
        });
        for delivery in owed {
            let wanted = settings
                .binding_for(&delivery.channel)
                .is_some_and(|binding| binding.reply);
            let Ok(issue) = delivery.thread.parse::<u64>() else {
                continue;
            };
            if !wanted {
                continue;
            }
            let body = format!(
                "_Recovered answer, may repeat an earlier one._\n\n{}",
                delivery.payload
            );
            let posted = self.api.post(&delivery.channel, issue, &body);
            self.conn.with(|conn| match posted {
                Ok(()) => ledger::delivered(conn, delivery.id, unix_now()).ok(),
                Err(error) => {
                    tracing::warn!(%error, "could not recover an answer");
                    ledger::attempted(conn, delivery.id).ok()
                }
            });
        }
    }
}

fn follow(binding: &GithubBinding, issue: u64, agent: &str) -> Follow {
    Follow {
        repo: binding.repo.clone(),
        issue,
        agent: agent.to_string(),
        turn: TurnState::new(false, false),
    }
}

/// Now, as GitHub writes a time.
fn iso_now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_core::connector::github::{Label, MARKER, User};
    use ginka_core::driver::{Registry, claude::ClaudeDriver};
    use ginka_protocol::ProjectName;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;

    const START: &str = "2027-01-01T00:00:00Z";
    const LATER: &str = "2027-01-02T00:00:00Z";

    /// A GitHub that answers from memory.
    #[derive(Default)]
    struct World {
        issues: Vec<Issue>,
        events: HashMap<u64, Vec<IssueEvent>>,
        comments: Vec<Comment>,
        posted: Vec<(u64, String)>,
    }

    #[derive(Clone, Default)]
    struct Scripted(Arc<Mutex<World>>);

    impl GithubApi for Scripted {
        fn labelled(&self, _: &str, _: &str) -> Result<Vec<Issue>> {
            Ok(self.0.lock().unwrap().issues.clone())
        }
        fn newest(&self, _: &str) -> Result<Vec<Issue>> {
            Ok(self.0.lock().unwrap().issues.clone())
        }
        fn issue(&self, _: &str, number: u64) -> Result<Issue> {
            let world = self.0.lock().unwrap();
            let found = world.issues.iter().find(|issue| issue.number == number);
            found.cloned().context("no such issue")
        }
        fn events(&self, _: &str, number: u64) -> Result<Vec<IssueEvent>> {
            let world = self.0.lock().unwrap();
            Ok(world.events.get(&number).cloned().unwrap_or_default())
        }
        fn comments(&self, _: &str, since: &str) -> Result<Vec<Comment>> {
            let world = self.0.lock().unwrap();
            let recent = world
                .comments
                .iter()
                .filter(|c| c.updated_at.as_str() >= since);
            Ok(recent.cloned().collect())
        }
        fn post(&self, _: &str, number: u64, body: &str) -> Result<()> {
            self.0.lock().unwrap().posted.push((number, body.into()));
            Ok(())
        }
        fn check(&self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    struct Fixture {
        inner: Arc<Inner>,
        github: Scripted,
        settings: GithubSettings,
        /// While this file exists, the agent does not finish its turn.
        hold: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new(change: impl FnOnce(&mut GithubBinding)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths::with_root(dir.path().join("state"));
            paths.ensure().unwrap();
            let repo = dir.path().join("comet");
            std::fs::create_dir_all(&repo).unwrap();
            std::fs::write(repo.join("README.md"), "hello").unwrap();
            for args in [
                &["init", "--initial-branch=main"][..],
                &["add", "."],
                &[
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-m",
                    "first",
                ],
            ] {
                let output = Command::new("git").arg("-C").arg(&repo).args(args).output();
                assert!(output.unwrap().status.success(), "git {args:?}");
            }

            let hold = dir.path().join("hold");
            let agent = dir.path().join("agent");
            std::fs::write(
                &agent,
                format!(
                    "#!/bin/sh\nwhile [ -e '{}' ]; do sleep 0.05; done\ncat <<'END'\n{}\nEND\n",
                    hold.display(),
                    [
                        r#"{"type":"system","subtype":"init","session_id":"v-1"}"#,
                        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"fixed it"}]}}"#,
                        r#"{"type":"result","subtype":"success","is_error":false,"result":"fixed it","session_id":"v-1"}"#,
                    ]
                    .join("\n")
                ),
            )
            .unwrap();
            std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();

            let hub = Arc::new(Hub::new(4096));
            let mut drivers = Registry::with_defaults();
            drivers.insert(Arc::new(ClaudeDriver::with_program(
                agent.to_string_lossy(),
            )));
            let mut service = Service::open(paths.clone(), hub.clone())
                .unwrap()
                .with_drivers(drivers);
            service
                .handle(Request::AddProject {
                    path: repo,
                    label: None,
                })
                .unwrap();

            let mut binding = GithubBinding {
                repo: "octo/comet".into(),
                project: ProjectName("comet".into()),
                ..GithubBinding::default()
            };
            change(&mut binding);
            let settings = GithubSettings {
                allowed_users: vec!["alice".into()],
                bindings: vec![binding],
                ..GithubSettings::default()
            };
            let github = Scripted::default();
            let inner = Inner::new(
                settings.clone(),
                Box::new(github.clone()),
                hub.clone(),
                Arc::new(Mutex::new(service)),
                ledger::Ledger::open(&paths.database()).unwrap(),
            );
            let events = hub.subscribe();
            let follower = inner.clone();
            std::thread::spawn(move || {
                while let Some(entry) = smol::block_on(events.next()) {
                    follower.on_daemon_event(entry.event);
                }
            });
            Self {
                inner,
                github,
                settings,
                hold,
                _dir: dir,
            }
        }

        fn poll(&self, now: &str) {
            self.inner.poll(&self.settings, now);
            let state = self.inner.state();
            assert_eq!(state.last_error, None);
        }

        fn sessions(&self) -> Vec<Session> {
            self.inner.host.sessions(None).unwrap()
        }

        fn issue(&self, number: u64, labelled_by: &str) {
            let mut world = self.github.0.lock().unwrap();
            world.issues.push(Issue {
                number,
                title: format!("Problem {number}"),
                body: None,
                state: "open".into(),
                html_url: format!("https://github.com/octo/comet/issues/{number}"),
                user: Some(User {
                    login: "eve".into(),
                }),
                created_at: LATER.into(),
                updated_at: LATER.into(),
                pull_request: None,
            });
            world.events.insert(
                number,
                vec![IssueEvent {
                    id: number * 10,
                    event: "labeled".into(),
                    actor: Some(User {
                        login: labelled_by.into(),
                    }),
                    created_at: LATER.into(),
                    label: Some(Label {
                        name: "ginka".into(),
                    }),
                }],
            );
        }

        fn says(&self, id: u64, issue: u64, body: &str, at: &str) {
            self.github.0.lock().unwrap().comments.push(Comment {
                id,
                html_url: format!("https://github.com/octo/comet/issues/{issue}#issuecomment-{id}"),
                issue_url: format!("https://api.github.com/repos/octo/comet/issues/{issue}"),
                body: Some(body.into()),
                user: Some(User {
                    login: "alice".into(),
                }),
                created_at: at.into(),
                updated_at: at.into(),
            });
        }

        fn posted(&self) -> Vec<(u64, String)> {
            self.github.0.lock().unwrap().posted.clone()
        }

        fn prompts(&self, session: &Session) -> usize {
            match self.inner.host.ask(Request::SessionTranscript {
                session: session.id.clone(),
                after: None,
                limit: None,
            }) {
                Ok(Response::Transcript { entries }) => entries
                    .iter()
                    .filter(|entry| matches!(entry.payload, TranscriptPayload::User { .. }))
                    .count(),
                other => panic!("expected a transcript, got {other:?}"),
            }
        }

        fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
            let started = Instant::now();
            while !done(self) {
                assert!(started.elapsed() < Duration::from_secs(20), "never: {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn until_quiet(&self) {
            self.until("the agents finish", |f| {
                f.sessions().iter().all(|session| !session.is_live())
            });
        }
    }

    #[test]
    fn a_label_from_an_allowed_person_starts_one_session_in_its_own_worktree() {
        let fixture = Fixture::new(|_| {});
        fixture.issue(12, "alice");
        fixture.issue(13, "eve");
        fixture.poll(START);
        assert!(
            fixture.sessions().is_empty(),
            "the first poll only marks where to begin"
        );
        fixture.poll(LATER);
        fixture.until_quiet();
        fixture.poll(LATER);
        let sessions = fixture.sessions();
        assert_eq!(sessions.len(), 1, "{sessions:?}");
        assert_eq!(
            sessions[0].origin,
            Some(fixture.settings.bindings[0].origin(12))
        );
        assert!(
            sessions[0].workspace.0.contains("issue-12"),
            "{:?}",
            sessions[0].workspace
        );
        assert!(
            fixture.posted().is_empty(),
            "nothing is written to github unless the binding says so"
        );
    }

    #[test]
    fn an_issue_past_the_cap_waits_on_github_and_runs_later() {
        let fixture = Fixture::new(|_| {});
        fixture.poll(START);
        std::fs::write(&fixture.hold, "").unwrap();
        fixture.issue(12, "alice");
        fixture.issue(13, "alice");
        fixture.poll(LATER);
        fixture.poll(LATER);
        assert_eq!(fixture.sessions().len(), 1);
        std::fs::remove_file(&fixture.hold).unwrap();
        fixture.until_quiet();
        fixture.poll(LATER);
        assert_eq!(fixture.sessions().len(), 2);
        fixture.until_quiet();
    }

    #[test]
    fn a_comment_continues_the_session_once_its_turn_is_over_and_is_answered() {
        let fixture = Fixture::new(|binding| binding.reply = true);
        fixture.issue(12, "eve");
        fixture.poll(START);
        std::fs::write(&fixture.hold, "").unwrap();
        fixture.says(1, 12, "/ginka fix this", "2027-01-02T00:00:01Z");
        fixture.poll(LATER);
        assert_eq!(fixture.sessions().len(), 1);

        // Asked mid-turn: held, along with the cursor.
        fixture.says(2, 12, "/ginka and a test", "2027-01-02T00:00:02Z");
        fixture.says(3, 12, "unrelated", "2027-01-02T00:00:03Z");
        fixture.poll(LATER);
        assert_eq!(fixture.prompts(&fixture.sessions()[0]), 1);
        std::fs::remove_file(&fixture.hold).unwrap();
        fixture.until("the first answer", |f| f.posted().len() == 1);
        fixture.until_quiet();

        fixture.poll(LATER);
        fixture.until("the second answer", |f| f.posted().len() == 2);
        fixture.until_quiet();
        fixture.poll(LATER);
        let sessions = fixture.sessions();
        assert_eq!(sessions.len(), 1, "the comment went to the same session");
        assert_eq!(fixture.prompts(&sessions[0]), 2);
        for (issue, body) in fixture.posted() {
            assert_eq!(issue, 12);
            assert!(body.starts_with("fixed it"), "{body}");
            assert!(body.ends_with(MARKER), "{body}");
        }
    }

    #[test]
    fn stop_reaches_a_running_turn_and_new_lets_the_next_request_start_over() {
        let fixture = Fixture::new(|binding| binding.reply = true);
        fixture.issue(12, "alice");
        fixture.poll(START);
        std::fs::write(&fixture.hold, "").unwrap();
        fixture.poll(LATER);
        fixture.says(1, 12, "/ginka stop", "2027-01-02T00:00:01Z");
        fixture.poll(LATER);
        fixture.until_quiet();
        fixture.until("the thread is told", |f| f.posted().len() == 1);
        assert!(
            fixture.posted()[0]
                .1
                .starts_with("The turn did not finish.")
        );

        std::fs::remove_file(&fixture.hold).unwrap();
        fixture.says(2, 12, "/ginka new", "2027-01-02T00:00:02Z");
        fixture.says(3, 12, "/ginka try again", "2027-01-02T00:00:03Z");
        fixture.poll(LATER);
        fixture.until_quiet();
        fixture.poll(LATER);
        let sessions = fixture.sessions();
        assert_eq!(sessions.len(), 2, "{sessions:?}");
        assert_eq!(
            sessions[0].workspace, sessions[1].workspace,
            "the issue keeps its worktree"
        );
    }

    /// Reads a public repository through the real `gh`, which needs a network
    /// and a login: `cargo test -p ginka-daemon -- --ignored live_gh`.
    #[test]
    #[ignore = "needs gh signed in and a network"]
    fn live_gh_answers_in_the_shapes_the_policy_reads() {
        let repo = "cli/cli";
        GhCli.check(repo).unwrap();
        let issues = GhCli.labelled(repo, "bug").unwrap();
        let first = issues.first().expect("cli/cli has open bugs");
        assert!(GhCli.issue(repo, first.number).unwrap().is_open_issue());
        let events = GhCli.events(repo, first.number).unwrap();
        assert!(events.iter().any(|event| event.label.is_some()));
        assert!(!GhCli.newest(repo).unwrap().is_empty());
        let since = (chrono::Utc::now() - chrono::Duration::days(7))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string();
        let comments = GhCli.comments(repo, &since).unwrap();
        assert!(comments.iter().any(|comment| comment.issue().is_some()));
        let missing = GhCli.check("cli/no-such-repository-here").unwrap_err();
        assert!(missing.to_string().contains("404"), "{missing}");
    }
}
