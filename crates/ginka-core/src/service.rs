//! The daemon's behaviour, with no transport attached.
//!
//! [`Service`] answers every [`Request`] in the protocol. The daemon wraps it
//! in a WebSocket and the CLI reaches it over that socket, but nothing in here
//! knows about sockets, which is what makes the whole capability surface
//! testable without spawning a server.
//!
//! It owns the database connection and is not `Sync`: the daemon serialises
//! requests through it. That is deliberate — SQLite writes are serialised
//! anyway, and one owner means no half-applied mutation can be observed.
//! What waits on the network is the exception: [`handle_shared`] runs that
//! wait with the service unlocked, between two locked steps.

use crate::agent::Supervisor;
use crate::checkpoint;
use crate::connector::{self, ConnectorControl};
use crate::driver::{AgentDriver, Registry, SessionSpec};
use crate::registry;
use crate::repositories::{self, Repository};
use crate::setup_trust;
use crate::stack;
use crate::{Paths, git, project, session};
use anyhow::{Context as _, Result};
use ginka_protocol::event::{AgentEvent, DaemonEvent};
use ginka_protocol::ids::slugify;
use ginka_protocol::model::TranscriptPayload;
use ginka_protocol::model::{
    AgentStatus, ChangeSource, Changes, Checkpoint, EVERY_AGENT, Project, ProjectKind, Session,
    SessionOrigin, SessionState, SideKind, SideOf, WorkspaceRepository, WorkspaceSummary, Worktree,
};
use ginka_protocol::provider::{AccessMode, OptionOutcome, ProviderKind, SessionOptions};
use ginka_protocol::rpc::{ProviderSetting, Request, Response};
use ginka_protocol::{CheckpointId, ProjectName, RpcError, SessionId, WorkspaceId};
use rusqlite::Connection;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

mod cleanup;
mod pr_watch;
pub use cleanup::clean_up_shared;
pub use pr_watch::{WatchPlan, poll_watches_shared};

/// The last prompt's position when a next one was asked for, and the answer once
/// there is one, which may be that nothing follows.
type Suggestion = (u64, Option<Option<String>>);

/// Where the service announces things that happened.
///
/// Every mutation is pushed as well as answered, because a second window and
/// the CLI have to see a workspace appear without polling for it.
pub trait EventSink: Send + Sync + 'static {
    /// Deliver one event to every connected client. Must not block.
    fn emit(&self, event: DaemonEvent);
}

/// An event sink that drops everything, for a service with no clients.
pub struct NullSink;

impl EventSink for NullSink {
    fn emit(&self, _event: DaemonEvent) {}
}

/// What becomes of a request's network outcome, run with the service
/// locked again.
type Finish = Box<dyn FnOnce(&mut Service) -> Result<Response, RpcError> + Send>;

/// How far [`Service::begin`] got with a request.
// Large only because `Response` is: a step lives for one request, never in
// a collection, so boxing the answer would buy nothing.
#[allow(clippy::large_enum_variant)]
enum Step {
    /// Answered, under the lock.
    Done(Result<Response, RpcError>),
    /// Waiting on the network is left: run it unlocked, then its [`Finish`]
    /// locked.
    Away(Box<dyn FnOnce() -> Finish + Send>),
}

/// Search the checkouts of a project for paths and lines matching `query`, up
/// to `limit` of each across all of them, in the order given.
fn search_worktrees(
    checkouts: &[(WorkspaceId, std::path::PathBuf)],
    query: &str,
    limit: Option<u32>,
) -> Result<(
    Vec<ginka_protocol::model::WorkspaceFileMatch>,
    Vec<ginka_protocol::model::WorkspaceContentMatch>,
)> {
    let limit = limit
        .map(|limit| limit as usize)
        .unwrap_or(crate::files::DEFAULT_LIMIT);
    let mut remaining_files = limit;
    let mut remaining_matches = limit;
    let mut files = Vec::new();
    let mut matches = Vec::new();
    for (workspace, path) in checkouts {
        if remaining_files == 0 && remaining_matches == 0 {
            break;
        }
        if remaining_files > 0 {
            let paths = crate::files::list(path)?;
            let found = crate::files::search(&paths, query, remaining_files);
            remaining_files = remaining_files.saturating_sub(found.len());
            files.extend(
                found
                    .into_iter()
                    .map(|file| ginka_protocol::model::WorkspaceFileMatch {
                        workspace: workspace.clone(),
                        path: file.path,
                    }),
            );
        }
        let found = crate::files::search_content(path, query, remaining_matches)?;
        remaining_matches = remaining_matches.saturating_sub(found.len());
        matches.extend(
            found
                .into_iter()
                .map(|hit| ginka_protocol::model::WorkspaceContentMatch {
                    workspace: workspace.clone(),
                    path: hit.path,
                    line: hit.line,
                    text: hit.text,
                }),
        );
    }
    Ok((files, matches))
}

/// Each worktree's git status, or `None` where git could not say.
fn read_statuses(
    worktrees: Vec<(WorkspaceId, std::path::PathBuf)>,
) -> Vec<(WorkspaceId, Option<ginka_protocol::model::BranchStatus>)> {
    crate::parallel::each(worktrees, |(id, path)| (id, git::branch_status(&path).ok()))
}

/// [`Service::poll_statuses`] for a service shared between connections: the
/// worktrees are listed under the lock, their statuses read without it.
pub fn poll_statuses_shared(service: &Mutex<Service>) {
    let lock = || {
        service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let worktrees = lock().status_plan();
    let read = read_statuses(worktrees);
    lock().take_statuses(read);
}

/// Answer a request for a service shared between connections, holding its
/// lock only while state is read or written.
///
/// A push, a pull, a sync, opening a pull request and reading its checks
/// wait on a remote for as long as it takes, a commit or a merge on the
/// project's hooks, and a checkout, a search, a diff or the workspace list on
/// the size of the repository; the service is unlocked for that wait, so every other window and command is still answered. What the
/// wait found is recorded under the lock again.
pub fn handle_shared(service: &Mutex<Service>, request: Request) -> Result<Response, RpcError> {
    let lock = || {
        service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let work = match lock().begin(request) {
        Step::Done(answer) => return answer,
        Step::Away(work) => work,
    };
    let finish = work();
    finish(&mut lock())
}

/// The daemon's request handler.
pub struct Service {
    paths: Paths,
    /// Shared with the supervisor's turn tasks, which append to transcripts
    /// while requests are being served. Every guard taken here is short-lived:
    /// nothing holds it across a git subprocess or a spawn.
    conn: Arc<Mutex<Connection>>,
    events: Arc<dyn EventSink>,
    drivers: Arc<Registry>,
    sessions: Supervisor,
    /// The shells running in this daemon. Owned here rather than by a window,
    /// so a build started in one keeps running when the window closes.
    terminals: crate::terminal::Terminals,
    /// Sessions being carried on in the vendor's own CLI, in one of those
    /// terminals. That process has the thread until it exits.
    in_cli: Arc<Mutex<std::collections::HashSet<SessionId>>>,
    /// The suggested next prompt of each conversation that was asked for one
    /// (`suggestion`), with the last prompt's position when it was asked for; `None` while it
    /// is being written. Not stored: one lost to a restart is asked for again.
    suggestions: Arc<Mutex<HashMap<SessionId, Suggestion>>>,
    /// Finding by meaning, shared with the thread that keeps it up to date.
    similar: Arc<crate::similar::Similar>,
    /// What each workspace's git status was the last time it was polled.
    ///
    /// Kept so the poller can push only what changed: a client redrawing its
    /// sidebar every minute because nothing happened is a worse answer than a
    /// client that is told when something did.
    statuses: std::collections::HashMap<WorkspaceId, ginka_protocol::model::BranchStatus>,
    /// The pull request each workspace's branch was last seen with.
    ///
    /// Filled by the daemon's poller from `gh`, never by a listing: the
    /// sidebar must not wait on the network to draw.
    pull_requests: std::collections::HashMap<WorkspaceId, ginka_protocol::model::PullRequest>,
    /// The pull requests read lately for the composer's `#`.
    pull_request_lists: Arc<crate::pull_requests::Lists>,
    /// What each recent turn added, for line attribution — read once per
    /// turn, since its snapshots never change.
    turn_lines: crate::attribution::TurnLinesCache,
    /// Workspaces whose worktree is being deleted or rewound off the lock,
    /// and which; closed to every other request until that is done.
    busy: std::collections::HashMap<WorkspaceId, &'static str>,
    /// The registry agents being installed, each by one request at a time.
    installing: std::collections::HashSet<String>,
    /// The last probe of the agent CLIs, and when it was taken.
    ///
    /// Probing runs two subprocesses per agent, and the sidebar asks on every
    /// tick; an installed CLI does not come and go between them.
    agents: Option<(std::time::Instant, Vec<AgentStatus>)>,
    /// What this machine has, once somebody has asked.
    machine: Option<ginka_protocol::model::MachineInfo>,
    /// Agents asked for their models since the daemon started, whatever came
    /// of it, so one that is signed out is not started again and again.
    /// `None` keeps the service from asking any.
    asked_for_models: Option<std::collections::HashSet<String>>,
    /// The daemon's settings as loaded at start and changed by requests
    /// since. The accounts live here (`docs/accounts.md` §3), so a change is
    /// written back to the file.
    settings: crate::settings::DaemonSettings,
    /// The last probe of every account's sign-in, and when it was taken.
    accounts: Option<(std::time::Instant, Vec<ginka_protocol::model::Account>)>,
    /// The public rate table, as last cached, for pricing the turns a vendor
    /// did not (§3.3 N13). Replaced by the daemon's daily refresh.
    rates: Option<crate::usage::RateTable>,
    /// Whether the drivers are the ones the settings describe, and so are
    /// built again when the settings file changes. Not for a service given
    /// its drivers, which is how a test puts a scripted agent in.
    drivers_follow_settings: bool,
    /// Where vendor session logs are read from, when a test says; otherwise
    /// the vendors' own directories (`usage::scan`).
    vendor_logs: Option<Vec<(std::path::PathBuf, crate::usage::scan::Format)>>,
    /// The home whose skills directories are read and written, when a test
    /// says; otherwise the daemon user's.
    skills_home: Option<std::path::PathBuf>,
    /// What was asked of the browsers and not answered yet.
    browser_calls: crate::browser_calls::BrowserCalls,
    /// Set when a sign-in terminal closed: whatever the vendor said before,
    /// the next `Accounts` asks again.
    accounts_stale: Arc<std::sync::atomic::AtomicBool>,
    /// The chat connectors the daemon registered, for `ListConnectors` and
    /// `TestConnector`. The service knows what they are called and nothing
    /// about how they connect (`docs/connectors.md` §2).
    connectors: Vec<Arc<dyn ConnectorControl>>,
    /// Where the `ginka` command is, for the MCP bridge every agent is
    /// handed (`crate::tools`). Looked up once: it does not move while the
    /// daemon runs, and the log says once when it is missing.
    cli: Option<std::path::PathBuf>,
    /// Where the agents' own CLIs keep their conversations, when a test
    /// says; otherwise the system login's directories (`cli_sessions`).
    cli_roots: Option<crate::cli_sessions::Roots>,
    /// What was last read from the CLIs' files, so reopening the list does
    /// not read them all again.
    cli_index: crate::cli_sessions::Index,
}

/// How long a probe of the agent CLIs is trusted for.
///
/// Long enough that a window ticking every fifteen seconds does not shell out
/// each time, short enough that signing in is noticed while the user is still
/// wondering why it said they had not.
const AGENT_PROBE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

impl Service {
    /// Build a service around an already-open database.
    pub fn new(paths: Paths, conn: Connection, events: Arc<dyn EventSink>) -> Self {
        let conn = Arc::new(Mutex::new(conn));
        // Read here rather than passed in: how many checkpoints a workspace
        // keeps is the user's setting, and a service built without one still
        // has to prune.
        let settings: crate::settings::DaemonSettings =
            crate::settings::load(&paths.daemon_settings());
        let cli = crate::tools::locate_cli();
        if cli.is_none() {
            tracing::warn!(
                "no `ginka` command found beside the daemon or on PATH; agents are started \
                 without Ginka's MCP bridge (set {} to name one)",
                crate::tools::CLI_ENV
            );
        }
        let rates = crate::usage::RateTable::load(&paths.rates_cache())
            .ok()
            .flatten();
        let similar = Arc::new(crate::similar::Similar::new(
            paths.similar(),
            paths.database(),
        ));
        similar.set(settings.similar_search);
        let service = Self {
            cli,
            sessions: Supervisor::new(
                conn.clone(),
                events.clone(),
                settings.checkpoint_limit,
                crate::blob::BlobStore::new(paths.blobs()),
            )
            .with_keep_awake(settings.keep_awake)
            .with_resume_after_limit(settings.resume_after_limit),
            paths,
            terminals: crate::terminal::Terminals::new(events.clone()),
            in_cli: Arc::default(),
            suggestions: Arc::default(),
            similar,
            conn,
            events,
            drivers: Arc::new(Registry::with_defaults()),
            statuses: std::collections::HashMap::new(),
            pull_requests: std::collections::HashMap::new(),
            pull_request_lists: Arc::default(),
            turn_lines: Default::default(),
            busy: Default::default(),
            agents: None,
            machine: None,
            asked_for_models: None,
            installing: Default::default(),
            settings,
            accounts: None,
            rates,
            drivers_follow_settings: false,
            vendor_logs: None,
            skills_home: None,
            browser_calls: Default::default(),
            accounts_stale: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            connectors: Vec::new(),
            cli_roots: None,
            cli_index: crate::cli_sessions::Index::default(),
        };
        service.resume_cleanups();
        service
    }

    /// Let a hosted connector be asked about and tested through the
    /// protocol. Registering the same id twice replaces the first.
    pub fn register_connector(&mut self, connector: Arc<dyn ConnectorControl>) {
        self.connectors
            .retain(|existing| existing.id() != connector.id());
        self.connectors.push(connector);
    }

    /// The daemon's settings as the service currently holds them.
    pub fn settings(&self) -> &crate::settings::DaemonSettings {
        &self.settings
    }

    /// Use these drivers rather than the ones this build ships.
    ///
    /// This is how the tests put a scripted agent behind the `claude` id, and
    /// how a user's configured binaries will be installed later.
    pub fn with_drivers(mut self, drivers: Registry) -> Self {
        self.drivers = Arc::new(drivers);
        self
    }

    /// Use the drivers the settings describe — each agent's binary and
    /// environment — and build them again when the settings file changes.
    pub fn with_settings_drivers(mut self) -> Self {
        self.drivers = Arc::new(Registry::from_settings(&self.settings));
        self.drivers_follow_settings = true;
        self
    }

    /// Ask agents whose models are not known yet, in the background, when
    /// the list of agents is read ([`crate::agent_models`]).
    pub fn with_model_discovery(mut self) -> Self {
        self.asked_for_models = Some(Default::default());
        self
    }

    /// Read vendor session logs from these places instead of the vendors'
    /// own directories. How a test keeps the scanner out of the real home.
    pub fn with_vendor_logs(
        mut self,
        roots: Vec<(std::path::PathBuf, crate::usage::scan::Format)>,
    ) -> Self {
        self.vendor_logs = Some(roots);
        self
    }

    /// Read the CLIs' conversations from these directories instead of the
    /// system login's. How a test keeps the list out of the real home.
    pub fn with_cli_roots(mut self, roots: crate::cli_sessions::Roots) -> Self {
        self.cli_roots = Some(roots);
        self
    }

    /// Read and write skills under this home instead of the daemon user's.
    pub fn with_skills_home(mut self, home: impl Into<std::path::PathBuf>) -> Self {
        self.skills_home = Some(home.into());
        self
    }

    fn home(&self) -> Option<std::path::PathBuf> {
        self.skills_home.clone().or_else(dirs::home_dir)
    }

    /// Where the vendors keep their session logs: Claude Code under its
    /// config directory's `projects`, Codex under its home's `sessions` — the
    /// default login's and each added login's.
    fn vendor_log_roots(&self) -> Vec<(std::path::PathBuf, crate::usage::scan::Format)> {
        use crate::usage::scan::Format;
        if let Some(roots) = &self.vendor_logs {
            return roots.clone();
        }
        if !self.settings.scan_vendor_logs {
            return Vec::new();
        }
        let mut roots = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            roots.push((home.join(".claude/projects"), Format::Claude));
            let codex = std::env::var_os("CODEX_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"));
            roots.push((codex.join("sessions"), Format::Codex));
        }
        for (id, account) in &self.settings.accounts {
            let home = crate::account::home(
                &self.settings,
                &self.paths,
                &ginka_protocol::AccountId(id.clone()),
            );
            match account.provider {
                ginka_protocol::ProviderKind::Claude => {
                    roots.push((home.join("projects"), Format::Claude))
                }
                ginka_protocol::ProviderKind::Codex => {
                    roots.push((home.join("sessions"), Format::Codex))
                }
                _ => {}
            }
        }
        // Logins that share their conversations have one store between them,
        // and reading it twice would count every turn twice.
        let mut seen = std::collections::HashSet::new();
        roots.retain(|(root, _)| match std::fs::canonicalize(root) {
            Ok(root) => seen.insert(root),
            Err(_) => true,
        });
        roots
    }

    /// What a scan of the vendor logs needs: where they are and where each
    /// was read to. Taken under the service's lock; the reading is not.
    pub fn outside_scan_plan(
        &self,
    ) -> (
        Vec<(std::path::PathBuf, crate::usage::scan::Format)>,
        std::collections::HashMap<String, crate::usage::scan::Watermark>,
    ) {
        let marks = crate::usage::watermarks(&self.conn()).unwrap_or_default();
        (self.vendor_log_roots(), marks)
    }

    /// Keep what a scan read, and where it got to. Returns how many requests
    /// were new.
    pub fn record_outside(
        &mut self,
        records: &[crate::usage::scan::Record],
        moved: &[(String, crate::usage::scan::Watermark)],
    ) -> usize {
        let conn = self.conn();
        let added = match crate::usage::store_outside(&conn, records) {
            Ok(added) => added,
            Err(error) => {
                tracing::error!(%error, "could not keep usage read from vendor logs");
                return 0;
            }
        };
        for (file, mark) in moved {
            if let Err(error) = crate::usage::save_watermark(&conn, file, mark) {
                tracing::warn!(%error, file, "could not remember where a vendor log was read to");
            }
        }
        added
    }

    /// Plan, read and keep a scan in one go — for tests, and for anything
    /// that does not mind holding the service while files are read.
    pub fn scan_outside_now(&mut self) -> usize {
        let (roots, marks) = self.outside_scan_plan();
        let (records, moved) = crate::usage::scan::collect(&roots, &marks);
        self.record_outside(&records, &moved)
    }

    /// Each project's name and its folders — its checkout and its
    /// worktrees — for placing usage by where it ran.
    fn project_folders(&self) -> Vec<(String, std::path::PathBuf)> {
        let Ok(projects) = self.projects() else {
            return Vec::new();
        };
        let mut folders = Vec::new();
        for project in projects {
            folders.push((project.name.0.clone(), project.path.clone()));
            for worktree in project::list_worktrees(&self.conn(), &project.name).unwrap_or_default()
            {
                folders.push((project.name.0.clone(), worktree.path));
            }
        }
        folders
    }

    /// Read the settings file again if it says something other than what the
    /// daemon is running with — someone edited it by hand — and say whether
    /// it did. A file that does not parse is left for the reader to fix, and
    /// the running settings stay. Keep-awake is read at start only.
    pub fn reload_settings_if_changed(&mut self) -> bool {
        let path = self.paths.daemon_settings();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return false;
        };
        let settings: crate::settings::DaemonSettings = match serde_json::from_str(&text) {
            Ok(settings) => settings,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "the edited settings do not parse; keeping the running ones");
                return false;
            }
        };
        if settings == self.settings {
            return false;
        }
        tracing::info!(path = %path.display(), "settings changed on disk; reading them again");
        self.take_settings(settings);
        true
    }

    /// Run with these settings from now on.
    fn take_settings(&mut self, settings: crate::settings::DaemonSettings) {
        self.settings = settings;
        self.similar.set(self.settings.similar_search);
        // What was probed under the old settings is stale.
        self.accounts = None;
        self.agents = None;
        if self.drivers_follow_settings {
            self.drivers = Arc::new(Registry::from_settings(&self.settings));
        }
    }

    /// Hand agents this `ginka` command as their MCP bridge, rather than the
    /// one found beside the daemon. How a test says where the CLI is.
    pub fn with_cli(mut self, cli: impl Into<std::path::PathBuf>) -> Self {
        self.cli = Some(cli.into());
        self
    }

    /// The MCP servers an agent starting in `worktree` is told about.
    fn mcp_servers(
        &self,
        worktree: &std::path::Path,
        session: &SessionId,
    ) -> Vec<crate::tools::McpServer> {
        let zg = self
            .settings
            .tools
            .zvec_grep
            .then(|| crate::tools::on_path("zg"))
            .flatten();
        crate::tools::servers_for(
            &self.settings.tools,
            &self.paths,
            worktree,
            Some(&session.0),
            self.cli.as_deref(),
            zg.as_deref(),
        )
    }

    /// Open the database `paths` points at, running migrations, and build a
    /// service around it.
    ///
    /// Sessions the previous daemon was running are marked failed here: their
    /// processes died with it, and leaving them looking like working agents is
    /// a lie the user would act on.
    pub fn open(paths: Paths, events: Arc<dyn EventSink>) -> Result<Self> {
        paths.ensure()?;
        let conn = crate::db::open(&paths.database())?;
        let orphans = session::mark_orphans_failed(&conn, now())?;
        if orphans > 0 {
            tracing::warn!(orphans, "sessions did not survive the previous daemon");
        }
        // The retention sweep (`docs/roadmap.md` §4.4): cost history is
        // interesting for a month and clutter forever.
        let settings: crate::settings::DaemonSettings =
            crate::settings::load(&paths.daemon_settings());
        match crate::usage::sweep(&conn, settings.retention_days) {
            Ok(swept) if swept > 0 => tracing::info!(swept, "swept old usage"),
            Err(error) => tracing::warn!(%error, "could not sweep old usage"),
            _ => {}
        }
        // Releases an update left because a turn was running them.
        for (id, agent) in &settings.acp_agents {
            crate::acp_registry::prune(&paths.acp_agents(), id, Some(agent));
        }
        Ok(Self::new(paths, conn, events))
    }

    /// Where this service keeps its state.
    pub fn paths(&self) -> &Paths {
        &self.paths
    }

    /// The database, locked for as long as the caller holds the guard.
    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Answer one request.
    ///
    /// Errors are protocol errors rather than `anyhow`: they cross a process
    /// boundary, so a client has to be able to match on `code` instead of
    /// reading a sentence.
    pub fn handle(&mut self, request: Request) -> Result<Response, RpcError> {
        match self.begin(request) {
            Step::Done(answer) => answer,
            Step::Away(work) => work()(self),
        }
    }

    /// Start a request: answer it, or — when it has to wait on the network —
    /// hand back the waiting to be done with the service unlocked
    /// ([`handle_shared`]) and what to do with its outcome afterwards.
    fn begin(&mut self, request: Request) -> Step {
        // What a cleanup removed is checked out again before anything that
        // brings the workspace back.
        let cleaned = match &request {
            Request::ArchiveWorkspace {
                workspace,
                archived: false,
            } => match self.to_restore(std::slice::from_ref(workspace)) {
                Ok(cleaned) => cleaned,
                Err(error) => return Step::Done(Err(error)),
            },
            // A batch with a stranger in it is refused whole, below.
            Request::ArchiveWorkspaces {
                project,
                workspaces,
                archived: false,
            } if workspaces
                .iter()
                .all(|id| id.parts().is_some_and(|(name, _)| name == *project)) =>
            {
                match self.to_restore(workspaces) {
                    Ok(cleaned) => cleaned,
                    Err(error) => return Step::Done(Err(error)),
                }
            }
            Request::SendMessage { session, .. } | Request::QueueMessage { session, .. } => {
                self.cleaned_behind(session)
            }
            _ => Vec::new(),
        };
        if !cleaned.is_empty() {
            return self.restore_then(
                cleaned.clone(),
                Box::new(move |service: &mut Service| {
                    for worktree in &cleaned {
                        project::set_archived(&service.conn(), &worktree.workspace_id(), false)
                            .map_err(failed)?;
                    }
                    service.handle(request)
                }),
            );
        }
        match request {
            Request::PreviewCleanup { project } => self.preview_cleanup(project.as_ref()),
            Request::Push {
                workspace,
                force_with_lease,
            } => self.away_in(
                &workspace,
                move |path| {
                    if force_with_lease {
                        git::push_with_lease(path)
                    } else {
                        git::push(path)
                    }
                },
                |service, worktree, _| {
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: worktree.project.clone(),
                    });
                    Ok(Response::Ack)
                },
            ),
            // The project's hooks run in a commit, for as long as they like —
            // and one may itself ask the daemon something.
            Request::Commit {
                workspace,
                message,
                all,
                amend,
                paths,
            } => self.away_in(
                &workspace,
                move |path| {
                    if !paths.is_empty() {
                        anyhow::ensure!(
                            all && !amend,
                            "selected files cannot be combined with staged-only or amend"
                        );
                        git::commit_selected(path, &message, &paths)
                    } else if amend {
                        git::amend(path, &message, all)
                    } else {
                        anyhow::ensure!(!message.trim().is_empty(), "a commit needs a message");
                        git::commit(path, &message, all)
                    }
                },
                |service, worktree, commit| {
                    // The branch moved, so what the sidebar says about it is stale.
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: worktree.project.clone(),
                    });
                    Ok(Response::Committed { commit })
                },
            ),
            Request::MergeWorkspace {
                workspace,
                into,
                message,
            } => {
                let planned = self.checkout_of(&workspace).and_then(|worktree| {
                    let root = self.root_of(&worktree)?;
                    let base = self.default_branch_of(&worktree)?;
                    Ok((worktree, root, base))
                });
                let (worktree, root, default_branch) = match planned {
                    Ok(planned) => planned,
                    Err(error) => return Step::Done(Err(error)),
                };
                let into = into
                    .filter(|branch| !branch.trim().is_empty())
                    .or_else(|| git::current_branch(&root))
                    .unwrap_or(default_branch);
                if into == worktree.branch {
                    return Step::Done(Err(RpcError::failed(format!(
                        "{into} is this workspace's own branch; choose another to merge into"
                    ))));
                }
                // Both the commit of what is left and the merge run the
                // project's hooks.
                Step::Away(Box::new(move || {
                    let merged = (|| {
                        if git::branch_status(&worktree.path)?.dirty {
                            let message = message
                                .filter(|message| !message.trim().is_empty())
                                .context(
                                    "the workspace has uncommitted work; give a message to commit it with",
                                )?;
                            git::commit(&worktree.path, &message, true)?;
                        }
                        git::merge_into(&root, &worktree.branch, &into)
                    })();
                    Box::new(move |service: &mut Service| {
                        let outcome = merged.map_err(failed)?;
                        service.events.emit(DaemonEvent::WorkspacesChanged {
                            project: worktree.project.clone(),
                        });
                        Ok(Response::Merged { outcome })
                    })
                }))
            }
            Request::SetAccountKey { id, key, replace } => self.set_account_key(&id, &key, replace),
            // The window does it, and a user may be asked first.
            Request::UseBrowser { workspace, action } => {
                if let Err(error) = self.worktree(&workspace) {
                    return Step::Done(Err(error));
                }
                let call = self.browser_calls.open();
                self.events.emit(DaemonEvent::BrowserAsked {
                    ask: call.id.clone(),
                    workspace,
                    action,
                });
                Step::Away(Box::new(move || {
                    let page = call.wait(
                        crate::browser_calls::TAKE_WITHIN,
                        crate::browser_calls::ANSWER_WITHIN,
                    );
                    Box::new(move |_: &mut Service| {
                        page.map(|page| Response::BrowserPage { page })
                            .map_err(RpcError::failed)
                    })
                }))
            }
            // Searching walks and reads the whole worktree, which in a large
            // repository is long enough to stall every other client — and the
            // reader is typing, so it is asked again on every keystroke.
            Request::WorkspaceFiles {
                workspace,
                query,
                limit,
            } => self.away_in(
                &workspace,
                move |path| {
                    let paths = crate::files::list(path)?;
                    Ok(crate::files::search(
                        &paths,
                        query.as_deref().unwrap_or_default(),
                        limit
                            .map(|limit| limit as usize)
                            .unwrap_or(crate::files::DEFAULT_LIMIT),
                    ))
                },
                |_, _, files| Ok(Response::Files { files }),
            ),
            Request::SearchContent {
                workspace,
                query,
                limit,
            } => self.away_in(
                &workspace,
                move |path| {
                    let limit = limit
                        .map(|limit| limit as usize)
                        .unwrap_or(crate::files::DEFAULT_LIMIT);
                    crate::files::search_content(path, &query, limit)
                },
                |_, _, matches| Ok(Response::Matches { matches }),
            ),
            Request::SearchProject {
                project,
                query,
                limit,
            } => {
                let checkouts = match self.checkouts_of(&project) {
                    Ok(checkouts) => checkouts,
                    Err(error) => return Step::Done(Err(error)),
                };
                Step::Away(Box::new(move || {
                    let found = search_worktrees(&checkouts, &query, limit);
                    Box::new(move |_: &mut Service| {
                        let (files, matches) = found.map_err(failed)?;
                        Ok(Response::WorkspaceMatches { files, matches })
                    })
                }))
            }
            // The model takes a moment to load, and every passage is looked at.
            Request::SearchSimilar {
                query,
                project,
                limit,
            } => {
                if let Some(name) = &project
                    && let Err(error) = self.project(name)
                {
                    return Step::Done(Err(error));
                }
                let (similar, roots) = (self.similar.clone(), self.similar_roots());
                let limit = limit.unwrap_or(5).clamp(1, 50) as usize;
                Step::Away(Box::new(move || {
                    let found = similar.search(&query, limit, project.as_ref(), &roots);
                    Box::new(move |_: &mut Service| {
                        let found = found.map_err(failed)?;
                        Ok(Response::Similar {
                            conversations: found.conversations,
                            files: found.files,
                        })
                    })
                }))
            }
            // Every window asks on its polling interval, and each worktree
            // is a `git status`: with a few large repositories that is long
            // enough to stall every other request. The worktrees are listed
            // under the lock, read without it, and summed up under it again.
            Request::ListWorkspaces { project } => {
                let listed = (|| {
                    let projects = match project {
                        Some(name) => vec![self.project(&name)?],
                        None => self.projects()?,
                    };
                    let mut worktrees = Vec::new();
                    for project in &projects {
                        registry::sync_worktrees(&self.conn(), project).map_err(failed)?;
                        let listed =
                            project::list_worktrees(&self.conn(), &project.name).map_err(failed)?;
                        for worktree in listed {
                            let others = repositories::list(&self.conn(), project, &worktree)
                                .map_err(failed)?;
                            let layer = stack::of(&self.conn(), &worktree).map_err(failed)?;
                            worktrees.push((worktree, others, layer));
                        }
                    }
                    Ok(worktrees)
                })();
                let worktrees = match listed {
                    Ok(worktrees) => worktrees,
                    Err(error) => return Step::Done(Err(error)),
                };
                Step::Away(Box::new(move || {
                    // Folders worked in where they are, which every workspace
                    // shares, are read once.
                    let mut folders: Vec<_> = worktrees
                        .iter()
                        .filter(|(worktree, ..)| worktree.cleaned_at.is_none())
                        .flat_map(|(_, others, _)| others)
                        .filter(|repository| !repository.own)
                        .map(|repository| repository.path.clone())
                        .collect();
                    folders.sort();
                    folders.dedup();
                    let shared = crate::parallel::each(folders, |path| {
                        let found = branch_and_status(&path);
                        (path, found)
                    })
                    .into_iter()
                    .collect();
                    let read = crate::parallel::each(worktrees, |(worktree, others, layer)| {
                        let state = GitState::read(&worktree, others, layer, &shared);
                        (worktree, state)
                    });
                    Box::new(move |service: &mut Service| {
                        Ok(Response::Workspaces {
                            workspaces: read
                                .into_iter()
                                .map(|(worktree, state)| service.summarize_with(worktree, state))
                                .collect(),
                        })
                    })
                }))
            }
            // Polled by the Git surface — staged and unstaged, from every
            // window showing it — and a `git diff` per turn for attribution
            // the first time a turn is seen.
            Request::WorkspaceChanges {
                workspace,
                source,
                context_lines,
            } => match self.plan_changes(workspace, source, context_lines) {
                Ok(plan) => Step::Away(Box::new(move || {
                    let read = plan.read();
                    Box::new(move |service: &mut Service| read.finish(service))
                })),
                Err(error) => Step::Done(Err(error)),
            },
            // A checkout of a large repository, its post-checkout hook and
            // the files `.worktreeinclude` copies take as long as they take.
            Request::CreateWorkspace {
                project,
                branch,
                base,
            } => {
                let project = match self.project(&project) {
                    Ok(project) => project,
                    Err(error) => return Step::Done(Err(error)),
                };
                if project.kind == ProjectKind::Plain {
                    return Step::Done(Err(RpcError::failed(format!(
                        "{} is a plain folder and has no worktrees",
                        project.name
                    ))));
                }
                // Worktrees live under Ginka's own directory rather than beside
                // the user's checkout, so the app never litters the repository
                // it was pointed at.
                let path = self
                    .paths
                    .worktrees()
                    .join(&project.name.0)
                    .join(slugify(&branch));
                match self.reclaim(&project, &path, &branch) {
                    Ok(None) => {}
                    Ok(Some(worktree)) => {
                        let id = worktree.workspace_id();
                        return self.restore_then(
                            vec![worktree],
                            Box::new(move |service: &mut Service| {
                                project::set_archived(&service.conn(), &id, false)
                                    .map_err(failed)?;
                                Ok(Response::Workspace {
                                    workspace: service.summarize(service.worktree(&id)?),
                                })
                            }),
                        );
                    }
                    Err(error) => return Step::Done(Err(error)),
                }
                Step::Away(Box::new(move || {
                    let checked_out =
                        repositories::check_out_all(&project, &path, &branch, base.as_deref());
                    Box::new(move |service: &mut Service| {
                        let made = checked_out.map_err(failed_because)?;
                        service.adopt_worktree(&project, &made, &branch)
                    })
                }))
            }
            Request::WorkspaceHistory { workspace, limit } => {
                let limit = limit.unwrap_or(50).min(200) as usize;
                self.away_in(
                    &workspace,
                    move |path| git::history(path, limit),
                    |_, _, commits| Ok(Response::History { commits }),
                )
            }
            // A worktree per attempt, each a checkout.
            Request::FanOut {
                project,
                branch_prefix,
                base,
                prompt,
                attempts,
            } => self.fan_out(project, &branch_prefix, base, prompt, attempts),
            // The post-checkout hook runs for as long as it likes.
            Request::CheckoutBranch {
                workspace,
                branch,
                create,
            } => self.away_in(
                &workspace,
                move |path| git::checkout(path, &branch, create),
                |service, worktree, _| {
                    // The workspace keeps its id; only its live branch moved,
                    // and the next listing reconciles that against git.
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: worktree.project.clone(),
                    });
                    Ok(Response::Ack)
                },
            ),
            // Deleting a large worktree takes as long as the disk does. The
            // workspace is closed to every other request meanwhile, so no
            // agent is started in a directory halfway through its deletion.
            Request::RemoveWorkspace { workspace, force } => {
                // Its folder is gone already; what is left is to forget it.
                if let Some(worktree) = self.cleaned(std::slice::from_ref(&workspace)).pop() {
                    return Step::Done(
                        project::forget_worktree(&self.conn(), &workspace)
                            .map_err(failed)
                            .map(|()| {
                                self.events.emit(DaemonEvent::WorkspacesChanged {
                                    project: worktree.project,
                                });
                                Response::Ack
                            }),
                    );
                }
                let planned = self.worktree(&workspace).and_then(|worktree| {
                    self.refuse_while_running(|running| *running == workspace)?;
                    let project = self.project(&worktree.project)?;
                    let others = repositories::own(&self.conn(), &worktree).map_err(failed)?;
                    Ok((worktree, project, others))
                });
                let (worktree, project, others) = match planned {
                    Ok(planned) => planned,
                    Err(error) => return Step::Done(Err(error)),
                };
                self.busy.insert(workspace.clone(), "being removed");
                Step::Away(Box::new(move || {
                    // Nothing goes while any of it would be refused. Its own
                    // worktree first: a workspace without the others would
                    // have its agents work in the project's folders.
                    let removed = (|| {
                        if !force && let Some(reason) = repositories::unsaved(&others)? {
                            anyhow::bail!("{reason}; remove it with force to lose them");
                        }
                        git::remove_worktree(&project.path, &worktree.path, force)
                    })();
                    let left = match &removed {
                        Ok(()) => repositories::remove(&others, force),
                        Err(_) => Ok(()),
                    };
                    Box::new(move |service: &mut Service| {
                        service.busy.remove(&workspace);
                        removed.map_err(failed)?;
                        registry::sync_worktrees(&service.conn(), &project).map_err(failed)?;
                        service.events.emit(DaemonEvent::WorkspacesChanged {
                            project: project.name,
                        });
                        left.map_err(failed_because)?;
                        Ok(Response::Ack)
                    })
                }))
            }
            Request::UndoTurn { checkpoint } => match self.plan_undo(&checkpoint) {
                Ok(plan) => plan,
                Err(error) => Step::Done(Err(error)),
            },
            Request::RestoreCheckpoint { checkpoint } => match self.plan_restore(&checkpoint) {
                Ok(plan) => plan,
                Err(error) => Step::Done(Err(error)),
            },
            Request::Pull { workspace } => self.away_in(
                &workspace,
                git::pull_fast_forward,
                |service, worktree, _| {
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: worktree.project.clone(),
                    });
                    Ok(Response::Ack)
                },
            ),
            Request::Sync { workspace } => {
                self.away_in(&workspace, git::sync, |service, worktree, synced| {
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: worktree.project.clone(),
                    });
                    Ok(Response::Synced {
                        pulled: synced.pulled,
                        pushed: synced.pushed,
                    })
                })
            }
            Request::StackWorkspace { on, branch } => match self.stack_workspace(&on, branch) {
                Ok(step) => step,
                Err(error) => Step::Done(Err(error)),
            },
            Request::Restack { workspace, push } => match self.restack(&workspace, push) {
                Ok(step) => step,
                Err(error) => Step::Done(Err(error)),
            },
            Request::CreatePullRequest { workspace, draft } => {
                let base = match self.pull_request_base(&workspace) {
                    Ok(base) => base,
                    Err(error) => return Step::Done(Err(error)),
                };
                self.away_in(
                    &workspace,
                    move |path| git::create_pull_request_with(path, draft, None, base.as_deref()),
                    move |service, worktree, url| {
                        // Known at once rather than on the poller's next beat: the
                        // reader just asked for it and is looking at the row.
                        if let Some(number) = git::pull_request_number(&url) {
                            let state = if draft {
                                ginka_protocol::model::PullRequestState::Draft
                            } else {
                                ginka_protocol::model::PullRequestState::Open
                            };
                            let pull_request = ginka_protocol::model::PullRequest {
                                number,
                                url: url.clone(),
                                state,
                                closed_at: None,
                            };
                            service.note_pull_request(worktree.workspace_id(), Some(pull_request));
                        }
                        // The push moved the branch's upstream, which the sidebar shows.
                        service.events.emit(DaemonEvent::WorkspacesChanged {
                            project: worktree.project.clone(),
                        });
                        Ok(Response::PullRequest { url })
                    },
                )
            }
            Request::PullRequestChecks { workspace } => {
                self.away_in(&workspace, crate::checks::read, |_, _, checks| {
                    Ok(Response::Checks { checks })
                })
            }
            Request::OpenLink { link } => match self.open_link(&link) {
                Ok(step) => step,
                Err(error) => Step::Done(Err(error)),
            },
            Request::FindPullRequests {
                workspace,
                project,
                query,
                limit,
            } => {
                let (checkout, own) = match (&workspace, &project) {
                    (Some(workspace), _) => match self.checkout_of(workspace) {
                        Ok(worktree) => (
                            worktree.path,
                            self.pull_requests.get(workspace).map(|own| own.number),
                        ),
                        Err(error) => return Step::Done(Err(error)),
                    },
                    (None, Some(project)) => match self.project(project) {
                        Ok(project) => (project.path, None),
                        Err(error) => return Step::Done(Err(error)),
                    },
                    (None, None) => {
                        return Step::Done(Err(RpcError::failed(
                            "name the workspace or the project whose pull requests to find",
                        )));
                    }
                };
                let lists = self.pull_request_lists.clone();
                let limit = limit.unwrap_or(20).clamp(1, 100) as usize;
                Step::Away(Box::new(move || {
                    let found = lists.find(&checkout, &query, own, limit);
                    Box::new(move |_| {
                        Ok(Response::PullRequests {
                            found: found.map_err(failed)?,
                        })
                    })
                }))
            }
            Request::WatchPullRequest {
                workspace,
                watch: true,
                ..
            } if workspace.repository().is_some() => Step::Done(Err(RpcError::failed(
                "only the pull request of the workspace's own repository can be watched",
            ))),
            Request::WatchPullRequest {
                workspace,
                watch: true,
                session,
            } => self.away_in(
                &workspace,
                crate::pr_watch::open_from,
                move |service, worktree, (number, url)| {
                    service.watch_pull_request(&worktree.workspace_id(), session, number, &url)
                },
            ),
            Request::WatchPullRequest {
                workspace,
                watch: false,
                ..
            } => Step::Done(self.unwatch_pull_request(&workspace)),
            // A clone takes as long as the repository is large.
            Request::CloneProject { url, into, label } => {
                let taken: Vec<String> = match self.projects() {
                    Ok(projects) => projects.into_iter().map(|known| known.name.0).collect(),
                    Err(error) => return Step::Done(Err(error)),
                };
                let planned = crate::clone::plan(&url, into, &self.paths.repositories(), &taken);
                let (url, into) = match planned {
                    Ok(planned) => planned,
                    Err(error) => return Step::Done(Err(failed(error))),
                };
                Step::Away(Box::new(move || {
                    let cloned = crate::clone::clone(&url, &into);
                    Box::new(move |service: &mut Service| {
                        cloned.map_err(failed)?;
                        service.add_project(&into, label.as_deref())
                    })
                }))
            }
            Request::ListRegistryAgents => Step::Away(Box::new(move || {
                let fetched = crate::acp_registry::Registry::fetch();
                Box::new(move |service: &mut Service| {
                    let (registry, error) = match fetched {
                        Ok(registry) => (registry, None),
                        Err(error) => (Default::default(), Some(format!("{error:#}"))),
                    };
                    Ok(Response::RegistryAgents {
                        agents: registry.listing(&service.settings.acp_agents),
                        error,
                    })
                })
            })),
            Request::InstallRegistryAgent { id } => {
                if !self.installing.insert(id.clone()) {
                    return Step::Done(Err(RpcError::failed(format!(
                        "{id} is already being installed"
                    ))));
                }
                let root = self.paths.acp_agents();
                Step::Away(Box::new(move || {
                    let installed = crate::acp_registry::Registry::fetch()
                        .and_then(|registry| crate::acp_registry::install(&registry, &id, &root));
                    Box::new(move |service: &mut Service| {
                        service.installing.remove(&id);
                        let agent = installed.map_err(failed_because)?;
                        service.registry_agent_installed(id, agent)
                    })
                }))
            }
            Request::PublishProject {
                project,
                repository,
                public,
            } => {
                let project = match self.project(&project) {
                    Ok(project) => project,
                    Err(error) => return Step::Done(Err(error)),
                };
                Step::Away(Box::new(move || {
                    let published =
                        crate::clone::publish(&project.path, repository.as_deref(), public);
                    Box::new(move |service: &mut Service| {
                        let url = published.map_err(failed)?;
                        project::set_has_origin(&service.conn(), &project.name, true)
                            .map_err(failed)?;
                        service.events.emit(DaemonEvent::ProjectsChanged);
                        service.events.emit(DaemonEvent::WorkspacesChanged {
                            project: project.name,
                        });
                        Ok(Response::Published { url })
                    })
                }))
            }
            Request::FixFailingChecks { workspace, agent } => self.away_in(
                &workspace,
                crate::checks::read,
                move |service, worktree, checks| {
                    let workspace = worktree.workspace_id();
                    let Some(prompt) = crate::checks::fix_prompt(&checks) else {
                        return Err(RpcError::failed(format!(
                            "no check on {workspace}'s pull request has failed"
                        )));
                    };
                    let prompt = in_checkout(&worktree, prompt);
                    service.hand_to_agent(workspace.workspace(), agent, prompt)
                },
            ),
            other => Step::Done(self.answer(other)),
        }
    }

    /// Plan network work on a workspace's worktree, or on one of its other
    /// repositories: the worktree is resolved
    /// now, under the lock; `work` runs on its path without it; `finish`
    /// takes the lock back to record what came of it. A failed `work` is the
    /// request's error and `finish` does not run.
    fn away_in<T: Send + 'static>(
        &mut self,
        workspace: &WorkspaceId,
        work: impl FnOnce(&std::path::Path) -> Result<T> + Send + 'static,
        finish: impl FnOnce(&mut Service, Worktree, T) -> Result<Response, RpcError> + Send + 'static,
    ) -> Step {
        let worktree = match self.checkout_of(workspace) {
            Ok(worktree) => worktree,
            Err(error) => return Step::Done(Err(error)),
        };
        Step::Away(Box::new(move || {
            let outcome = work(&worktree.path);
            Box::new(move |service: &mut Service| {
                let outcome = outcome.map_err(failed)?;
                finish(service, worktree, outcome)
            })
        }))
    }

    /// Find what a link opens here. Which project is a checkout of the
    /// repository it names is asked of git, without the lock.
    fn open_link(&self, link: &str) -> Result<Step, RpcError> {
        let link = crate::links::parse(link).map_err(failed)?;
        let mut target = ginka_protocol::model::LinkTarget {
            prompt: link.prompt,
            agent: link.agent,
            model: link.model,
            cleaned: link.cleaned,
            ..Default::default()
        };
        if let Some(id) = link.session {
            let session = crate::session::find_by_prefix(&self.conn(), &id)
                .map_err(failed)?
                .ok_or_else(|| {
                    RpcError::not_found("the linked conversation is not on this machine")
                })?;
            target.workspace = Some(session.workspace);
            target.session = Some(session.id);
            return Ok(Step::Done(Ok(Response::LinkTarget { target })));
        }
        let Some(repository) = link.repository else {
            return Ok(Step::Done(Ok(Response::LinkTarget { target })));
        };
        if let Some(number) = link.pull_request {
            target.workspace = self
                .pull_requests
                .iter()
                .find(|(_, open)| {
                    crate::links::pull_request(&open.url)
                        .is_some_and(|(at, of)| of == number && at.is(&repository))
                })
                .map(|(workspace, _)| workspace.clone());
            if target.workspace.is_some() {
                return Ok(Step::Done(Ok(Response::LinkTarget { target })));
            }
        }
        let projects: Vec<(ProjectName, std::path::PathBuf)> = self
            .projects()?
            .into_iter()
            .map(|project| (project.name, project.path))
            .collect();
        Ok(Step::Away(Box::new(move || {
            let found = projects.into_iter().find(|(_, path)| {
                git::remote_addresses(path)
                    .iter()
                    .filter_map(|address| crate::links::Repository::of_address(address))
                    .any(|known| known.is(&repository))
            });
            target.project = found.map(|(name, _)| name);
            if target.project.is_none() {
                target.missing_repository = Some(repository.to_string());
            }
            if let Some(number) = link.pull_request {
                // `#12` means this one only in its own repository.
                let named = match &target.project {
                    Some(_) => format!("#{number}"),
                    None => format!("{repository}#{number}"),
                };
                target.prompt = Some(match target.prompt.take() {
                    Some(prompt) => format!("{named} {prompt}"),
                    None => format!("{named} "),
                });
            }
            Box::new(move |_| Ok(Response::LinkTarget { target }))
        })))
    }

    /// Register a folder and adopt the worktrees it has.
    fn add_project(
        &mut self,
        path: &std::path::Path,
        label: Option<&str>,
    ) -> Result<Response, RpcError> {
        let project = registry::register_project_as(&self.conn(), path, label).map_err(failed)?;
        registry::sync_worktrees(&self.conn(), &project).map_err(failed)?;
        self.events.emit(DaemonEvent::ProjectsChanged);
        self.events.emit(DaemonEvent::WorkspacesChanged {
            project: project.name.clone(),
        });
        Ok(Response::Project { project })
    }

    /// Answer a request that needs nothing from the network, start to end
    /// under the lock.
    fn answer(&mut self, request: Request) -> Result<Response, RpcError> {
        match request {
            Request::Ping => Ok(Response::Ack),
            // Waiting on a remote or the project's hooks: [`Service::begin`]
            // splits these.
            Request::Commit { .. }
            | Request::UseBrowser { .. }
            | Request::SetAccountKey { .. }
            | Request::MergeWorkspace { .. }
            | Request::Push { .. }
            | Request::Pull { .. }
            | Request::Sync { .. }
            | Request::CreatePullRequest { .. }
            | Request::PullRequestChecks { .. }
            | Request::FindPullRequests { .. }
            | Request::OpenLink { .. }
            | Request::FixFailingChecks { .. }
            | Request::WatchPullRequest { .. }
            | Request::CloneProject { .. }
            | Request::PublishProject { .. }
            | Request::ListRegistryAgents
            | Request::InstallRegistryAgent { .. }
            | Request::CreateWorkspace { .. }
            | Request::StackWorkspace { .. }
            | Request::Restack { .. }
            | Request::FanOut { .. }
            | Request::CheckoutBranch { .. }
            | Request::RemoveWorkspace { .. }
            | Request::RestoreCheckpoint { .. }
            | Request::UndoTurn { .. }
            | Request::ListWorkspaces { .. }
            | Request::WorkspaceChanges { .. }
            | Request::WorkspaceHistory { .. }
            | Request::WorkspaceFiles { .. }
            | Request::SearchContent { .. }
            | Request::SearchProject { .. }
            | Request::SearchSimilar { .. }
            | Request::PreviewCleanup { .. } => self.handle(request),

            Request::ListProjects => Ok(Response::Projects {
                projects: self.projects()?,
            }),
            Request::ListWorkspaceFolders { project } => {
                self.project(&project)?;
                Ok(Response::WorkspaceFolders {
                    folders: project::list_workspace_folders(&self.conn(), &project)
                        .map_err(failed)?,
                })
            }
            Request::SetProjectLabel { project, label } => {
                let label = label.trim();
                let label = (!label.is_empty()).then_some(label);
                if !project::set_label(&self.conn(), &project, label).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no project named {project}")));
                }
                self.events.emit(DaemonEvent::ProjectsChanged);
                Ok(Response::Ack)
            }
            Request::EditProjectFolders {
                project,
                add,
                remove,
            } => {
                let mut project = self.project(&project)?;
                let folders = project::edited_folders(&project, &add, &remove)
                    .map_err(|error| RpcError::failed(format!("{error:#}")))?;
                if folders != project.folders {
                    project::set_project_folders(&self.conn(), &project.name, &folders)
                        .map_err(failed)?;
                    project.folders = folders;
                    self.events.emit(DaemonEvent::ProjectsChanged);
                }
                Ok(Response::Project { project })
            }
            Request::ProjectSetup { project } => self.project_setup(&project),
            Request::AllowSetup {
                project,
                folder,
                commands,
            } => {
                self.setup_folder(&project, &folder)?;
                let setup = crate::setup::read(&folder)
                    .map_err(|error| RpcError::failed(format!("{error:#}")))?;
                if setup.commands != commands {
                    return Err(RpcError::failed(
                        "the setup has changed since it was shown; look at it again",
                    ));
                }
                self.allow_setup(&folder, &commands)?;
                self.project_setup(&project)
            }
            Request::SaveSetup {
                project,
                folder,
                copy,
                commands,
            } => {
                self.setup_folder(&project, &folder)?;
                let setup = crate::setup::Setup {
                    copy: filled(copy),
                    commands: filled(commands),
                };
                crate::setup::write(&folder, &setup)
                    .map_err(|error| RpcError::failed(format!("{error:#}")))?;
                self.allow_setup(&folder, &setup.commands)?;
                self.project_setup(&project)
            }
            Request::SkipSetup { workspace } => {
                let worktree = self.worktree(&workspace)?;
                setup_trust::skip(&self.conn(), &worktree.project, &worktree.name)
                    .map_err(failed)?;
                self.events.emit(DaemonEvent::WorkspacesChanged {
                    project: worktree.project,
                });
                Ok(Response::Ack)
            }
            Request::MoveProject { project, index } => {
                if !project::move_to(&self.conn(), &project, index as usize).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no project named {project}")));
                }
                self.events.emit(DaemonEvent::ProjectsChanged);
                Ok(Response::Ack)
            }
            Request::AddProject { path, label } => self.add_project(&path, label.as_deref()),
            Request::RemoveProject { project } => {
                self.refuse_while_running(|workspace| {
                    workspace.parts().is_some_and(|(owner, _)| owner == project)
                })?;
                if !project::remove_project(&self.conn(), &project).map_err(failed)? {
                    return Err(self.no_such_project(&project));
                }
                self.events.emit(DaemonEvent::ProjectsChanged);
                Ok(Response::Ack)
            }

            Request::CreateScratchWorkspace { name } => {
                let project = registry::create_scratch_workspace(
                    &self.conn(),
                    &self.paths,
                    name.as_deref(),
                    &today(),
                )
                .map_err(failed)?;
                self.events.emit(DaemonEvent::ProjectsChanged);
                self.events.emit(DaemonEvent::WorkspacesChanged {
                    project: project.name.clone(),
                });

                let worktree = project::list_worktrees(&self.conn(), &project.name)
                    .map_err(failed)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        RpcError::failed("the scratch directory was made but not registered")
                    })?;
                Ok(Response::Workspace {
                    workspace: self.summarize(worktree),
                })
            }
            Request::SetWorkspaceFolder { workspace, folder } => {
                if !project::set_folder(&self.conn(), &workspace, folder.as_deref())
                    .map_err(failed)?
                {
                    return Err(RpcError::not_found(format!(
                        "no workspace named {workspace}"
                    )));
                }
                if let Some((project, _)) = workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }
            Request::SetWorkspaceFolders {
                project,
                workspaces,
                folder,
            } => {
                project::set_folders(&self.conn(), &project, &workspaces, folder.as_deref())
                    .map_err(failed)?;
                self.events.emit(DaemonEvent::WorkspacesChanged { project });
                Ok(Response::Ack)
            }
            Request::PinWorkspaces {
                project,
                workspaces,
                pinned,
            } => {
                project::set_pins(&self.conn(), &project, &workspaces, pinned).map_err(failed)?;
                self.events.emit(DaemonEvent::WorkspacesChanged { project });
                Ok(Response::Ack)
            }
            Request::ArchiveWorkspaces {
                project,
                workspaces,
                archived,
            } => {
                project::set_archives(&self.conn(), &project, &workspaces, archived)
                    .map_err(failed)?;
                self.events.emit(DaemonEvent::WorkspacesChanged { project });
                Ok(Response::Ack)
            }
            Request::SnoozeWorkspace { workspace, until } => {
                if until.is_some_and(|until| until <= now()) {
                    return Err(RpcError::failed(
                        "a workspace is put aside until a time to come",
                    ));
                }
                if !project::set_snooze(&self.conn(), &workspace, until).map_err(failed)? {
                    return Err(RpcError::not_found(format!(
                        "no workspace named {workspace}"
                    )));
                }
                if let Some((project, _)) = workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }
            Request::StashPrompt { text } => {
                if text.trim().is_empty() {
                    return Err(RpcError::failed("there is no prompt to put aside"));
                }
                session::stash(&self.conn(), &text, now()).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::ListApprovals { project } => Ok(Response::Approvals {
                approvals: crate::approval::list(&self.conn(), project.as_ref()).map_err(failed)?,
            }),
            Request::ForgetApproval { id } => {
                if !crate::approval::forget(&self.conn(), id).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no approval with id {id}")));
                }
                Ok(Response::Ack)
            }
            Request::TakeStashedPrompt => Ok(Response::Draft {
                text: session::take_stashed(&self.conn())
                    .map_err(failed)?
                    .unwrap_or_default(),
            }),
            Request::SetModelPrice {
                model,
                price,
                same_as,
            } => {
                let model = model.trim().to_string();
                let same_as = same_as.map(|other| other.trim().to_string());
                if model.is_empty() {
                    return Err(RpcError::failed("name a model"));
                }
                if price.is_some() && same_as.is_some() {
                    return Err(RpcError::failed(
                        "a model counted as another takes its price from it",
                    ));
                }
                if let Some(price) = &price {
                    let given = [
                        Some(price.input),
                        Some(price.output),
                        price.cache_read,
                        price.cache_write,
                    ];
                    if given
                        .into_iter()
                        .flatten()
                        .any(|cost| !cost.is_finite() || cost < 0.0)
                    {
                        return Err(RpcError::failed("a price is zero or more dollars"));
                    }
                }
                if same_as
                    .as_ref()
                    .is_some_and(|other| other.is_empty() || *other == model)
                {
                    return Err(RpcError::failed("name another model to count it as"));
                }
                let mut settings = self.settings.clone();
                settings.model_prices.remove(&model);
                settings.model_aliases.remove(&model);
                if let Some(price) = price {
                    settings.model_prices.insert(model, price);
                } else if let Some(other) = same_as {
                    settings.model_aliases.insert(model, other);
                }
                crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
                self.take_settings(settings);
                Ok(Response::Ack)
            }
            Request::SetAddedModel {
                agent,
                model,
                added,
            } => {
                let model = model.trim().to_string();
                let mut settings = self.settings.clone();
                let of_agent = settings.added_models.entry(agent.clone()).or_default();
                if !added {
                    if !of_agent.remove(&model) {
                        return Err(RpcError::not_found(format!(
                            "no model {model} was added for {agent}"
                        )));
                    }
                } else {
                    let driver = self.driver(&agent)?;
                    if !driver.takes_unlisted_models() {
                        return Err(RpcError::failed(format!(
                            "{} runs only the models it lists; add {model} in its own \
                             configuration",
                            driver.display_name()
                        )));
                    }
                    if !ginka_protocol::provider::is_model_id(&model) {
                        return Err(RpcError::failed(
                            "a model id has no blanks and does not begin with a dash",
                        ));
                    }
                    let listed = self.agents().into_iter().any(|status| {
                        status.id == agent
                            && status.models.iter().any(|m| m.id == model && !m.added)
                    });
                    if listed {
                        return Err(RpcError::failed(format!("{agent} lists {model} already")));
                    }
                    of_agent.insert(model);
                }
                settings.added_models.retain(|_, models| !models.is_empty());
                crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
                // Not `take_settings`: nothing an agent was probed for changed.
                self.settings = settings;
                self.events.emit(DaemonEvent::AgentsChanged);
                Ok(Response::Ack)
            }
            Request::SetFavoriteModel {
                agent,
                model,
                favorite,
            } => {
                let mut settings = self.settings.clone();
                let of_agent = settings.favorite_models.entry(agent.clone()).or_default();
                if favorite {
                    let listed = self.agents().into_iter().any(|status| {
                        status.id == agent && status.models.iter().any(|m| m.id == model)
                    });
                    if !listed {
                        return Err(RpcError::not_found(format!(
                            "{agent} does not offer a model {model}"
                        )));
                    }
                    of_agent.insert(model);
                } else if !of_agent.remove(&model) {
                    return Err(RpcError::not_found(format!(
                        "{model} is not a favorite of {agent}"
                    )));
                }
                settings
                    .favorite_models
                    .retain(|_, models| !models.is_empty());
                crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
                // Nothing an agent was probed for changed.
                self.settings = settings;
                self.events.emit(DaemonEvent::AgentsChanged);
                Ok(Response::Ack)
            }
            Request::PinWorkspace { workspace, pinned } => {
                if !project::set_pinned(&self.conn(), &workspace, pinned).map_err(failed)? {
                    return Err(RpcError::not_found(format!(
                        "no workspace named {workspace}"
                    )));
                }
                if let Some((project, _)) = workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }
            Request::ArchiveWorkspace {
                workspace,
                archived,
            } => {
                if !project::set_archived(&self.conn(), &workspace, archived).map_err(failed)? {
                    return Err(RpcError::not_found(format!(
                        "no workspace named {workspace}"
                    )));
                }
                if let Some((project, _)) = workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }

            Request::SetWorkspaceStatus {
                workspace,
                path,
                note,
            } => {
                let workspace = match (workspace, path) {
                    (Some(workspace), _) => workspace,
                    (None, Some(path)) => self.workspace_holding(&path)?,
                    (None, None) => {
                        return Err(RpcError::failed("name a workspace, or the path inside one"));
                    }
                };
                if !project::set_status_note(&self.conn(), &workspace, note.as_deref(), now())
                    .map_err(failed)?
                {
                    return Err(RpcError::not_found(format!(
                        "no workspace named {workspace}"
                    )));
                }
                if let Some((project, _)) = workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }

            Request::CheckAgentUpdates => {
                let agents = self.agents();
                let from_registry = self.settings.acp_agents.clone();
                let events = self.events.clone();
                // The registry is the network: never under the service's
                // lock, and a slow answer only delays its own event.
                std::thread::spawn(move || {
                    let mut updates = crate::agent_updates::check(&agents, |url| {
                        Ok(ureq::get(url)
                            .call()?
                            .body_mut()
                            .with_config()
                            .limit(256 * 1024)
                            .read_to_string()?)
                    });
                    if !from_registry.is_empty() {
                        let registry = crate::acp_registry::Registry::fetch()
                            .inspect_err(|error| tracing::warn!("{error:#}"))
                            .ok();
                        updates.extend(crate::agent_updates::check_registry(
                            &from_registry,
                            registry.as_ref(),
                        ));
                    }
                    events.emit(DaemonEvent::AgentUpdatesChecked { updates });
                });
                Ok(Response::Ack)
            }
            Request::RemoveRegistryAgent { id } => self.remove_registry_agent(&id),
            Request::LoginRegistryAgent {
                id,
                workspace,
                rows,
                cols,
            } => self.login_registry_agent(&id, &workspace, rows, cols),
            Request::MakeLink {
                session,
                prompt,
                workspace,
                project,
                agent,
                model,
            } => {
                if let Some(session) = &session {
                    self.session(session)?;
                }
                let checkout = match (&workspace, &project) {
                    (Some(workspace), _) => Some(self.checkout_of(workspace)?.path),
                    (None, Some(project)) => Some(self.project(project)?.path),
                    (None, None) => None,
                };
                let repository = checkout
                    .map(|path| {
                        git::remote_addresses(&path)
                            .iter()
                            .find_map(|address| crate::links::Repository::of_address(address))
                            .ok_or_else(|| {
                                RpcError::failed(
                                    "the repository has no remote that others could open",
                                )
                            })
                    })
                    .transpose()?;
                let link = crate::links::write(&crate::links::Link {
                    session: session.map(|session| session.0),
                    prompt,
                    repository,
                    agent,
                    model,
                    ..Default::default()
                })
                .map_err(failed)?;
                Ok(Response::Link { link })
            }
            Request::ListAgents => Ok(Response::Agents {
                agents: self.agents(),
            }),
            Request::Machine => Ok(Response::Machine {
                // Nothing in it changes while the daemon runs.
                machine: self
                    .machine
                    .get_or_insert_with(crate::machine::probe)
                    .clone(),
            }),
            Request::Accounts => Ok(Response::Accounts {
                accounts: self.accounts(),
            }),
            Request::AddAccount {
                id,
                provider,
                label,
                home,
                isolated,
            } => {
                let driver = self.drivers.get(provider.as_str()).ok_or_else(|| {
                    account_error(crate::account::AccountError::NoDriver(provider))
                })?;
                let mut settings = self.settings.clone();
                crate::account::add(
                    &mut settings,
                    &self.paths,
                    id.clone(),
                    provider,
                    label,
                    driver.home_variable(),
                    home,
                )
                .map_err(account_error)?;
                let shares = !isolated && driver.shared_state().is_some();
                if shares && let Some(default_home) = self.default_home(driver.as_ref()) {
                    settings.accounts.get_mut(&id.0).expect("just added").shared = true;
                    crate::account::prepare(
                        &settings,
                        &self.paths,
                        &id,
                        driver.as_ref(),
                        Some(&default_home),
                    )
                    .map_err(account_error)?;
                }
                self.settings = settings;
                self.save_settings()?;
                self.accounts = None;
                self.events.emit(DaemonEvent::AccountsChanged);
                // Listed rather than probed: the directory is empty until the
                // user signs in, and asking the vendor about it now would only
                // say so slowly.
                let account = crate::account::list(&self.settings, &self.paths, &self.drivers)
                    .into_iter()
                    .find(|account| account.id == id)
                    .ok_or_else(|| RpcError::failed("the account was added but is not listed"))?;
                Ok(Response::Account { account })
            }
            Request::RemoveAccount { id, delete_home } => {
                // Only with a directory Ginka made, which is the only kind
                // that goes too.
                let made_here = self
                    .settings
                    .accounts
                    .get(&id.0)
                    .is_some_and(|account| account.home.is_none());
                if delete_home && made_here {
                    let (driver, env) = self.account_env(&id)?;
                    if let Some(command) = driver.logout_command() {
                        crate::account::key::sign_out(&command, &env).map_err(RpcError::failed)?;
                    }
                }
                crate::account::remove(&mut self.settings, &self.paths, &id, delete_home)
                    .map_err(account_error)?;
                self.save_settings()?;
                self.accounts = None;
                self.events.emit(DaemonEvent::AccountsChanged);
                Ok(Response::Ack)
            }
            Request::ShareAccount { id } => {
                let provider =
                    crate::account::provider_of(&self.settings, &id).map_err(account_error)?;
                let driver = self.driver(&provider)?;
                // A turn in progress is writing to the files about to move.
                let busy = session::list(&self.conn(), None)
                    .map_err(failed)?
                    .into_iter()
                    .any(|session| session.account == id && self.sessions.is_running(&session.id));
                if busy {
                    return Err(RpcError::failed(format!(
                        "an agent is working on {id}; share it once the turn ends"
                    )));
                }
                let default_home = self.default_home(driver.as_ref()).ok_or_else(|| {
                    RpcError::failed("this user has no home directory to share from")
                })?;
                crate::account::share(
                    &mut self.settings,
                    &self.paths,
                    &id,
                    driver.as_ref(),
                    &default_home,
                )
                .map_err(account_error)?;
                self.save_settings()?;
                self.accounts = None;
                self.events.emit(DaemonEvent::AccountsChanged);
                Ok(Response::Ack)
            }
            Request::SwitchSession {
                session,
                account,
                agent,
                model,
            } => self.switch_session(&session, account, agent.as_deref(), model),
            Request::MoveSession { session, workspace } => self.move_session(&session, &workspace),
            Request::SelectAccount { id } => {
                crate::account::select(&mut self.settings, &id).map_err(account_error)?;
                self.save_settings()?;
                self.accounts = None;
                self.events.emit(DaemonEvent::AccountsChanged);
                Ok(Response::Ack)
            }
            Request::LoginAccount {
                id,
                workspace,
                rows,
                cols,
            } => self.login_account(&id, &workspace, rows, cols),
            Request::RefreshPlanUsage { account } => self.refresh_plan_usage(&account),
            Request::SpendResetCredit { account } => self.spend_reset_credit(&account),
            Request::ListSessions { workspace, origin } => Ok(Response::Sessions {
                sessions: match origin {
                    Some(origin) => session::find_by_origin(&self.conn(), &origin)
                        .map_err(failed)?
                        .into_iter()
                        .filter(|session| {
                            workspace
                                .as_ref()
                                .is_none_or(|wanted| &session.workspace == wanted)
                        })
                        .collect(),
                    None => session::list(&self.conn(), workspace.as_ref()).map_err(failed)?,
                },
            }),
            Request::StartSession {
                workspace,
                agent,
                prompt,
                model,
                reasoning_effort,
                service_tier,
                account,
                access_mode,
                origin,
            } => self.start_session(
                workspace,
                &agent,
                prompt,
                model,
                reasoning_effort,
                service_tier,
                account,
                access_mode.unwrap_or_default(),
                origin,
            ),
            Request::UpdateSessionOptions {
                session,
                model,
                reasoning_effort,
                service_tier,
            } => self.update_session_options(&session, model, reasoning_effort, service_tier),
            Request::SetSessionAccess {
                session,
                access_mode,
            } => self.set_session_access(&session, access_mode),
            Request::CloseSessionOrigin { session } => {
                self.session(&session)?;
                if !session::close_origin(&self.conn(), &session).map_err(failed)? {
                    return Err(RpcError::failed(format!(
                        "session {session} did not come from a chat platform"
                    )));
                }
                Ok(Response::Ack)
            }
            Request::SendMessage { session, text } => {
                let workspace = self.session(&session)?.workspace;
                let sent = self.send_message(&session, text)?;
                self.wake_workspace(&workspace);
                Ok(sent)
            }
            Request::QueuedMessages { session } => {
                self.session(&session)?;
                Ok(Response::QueuedMessages {
                    messages: self.sessions.queued_messages(&session),
                    can_send_now: self.sessions.can_send_queued_message_now(&session),
                    paused: self.sessions.queue_paused(&session),
                    resume_at: self.sessions.queue_resume_at(&session),
                })
            }
            Request::QueueMessage { session, text } => {
                let workspace = self.session(&session)?.workspace;
                self.wake_workspace(&workspace);
                if self.sessions.would_wait(&session) {
                    let text = self.expand_attachments(&text);
                    self.sessions.enqueue(&session, text).map_err(failed)?;
                    Ok(Response::Ack)
                } else {
                    // Nothing to wait behind: a queue of one is a send.
                    self.send_message(&session, text)
                }
            }
            Request::InterruptWithQueuedMessage { session, id } => {
                self.session(&session)?;
                let stopped = self
                    .sessions
                    .interrupt_with_queued(&session, id)
                    .map_err(failed)?;
                if !stopped {
                    self.dispatch_front(&session)?;
                }
                Ok(Response::Ack)
            }
            Request::SetQueuePaused { session, paused } => {
                self.session(&session)?;
                if self.sessions.set_queue_paused(&session, paused) {
                    self.dispatch_front(&session)?;
                }
                Ok(Response::Ack)
            }
            Request::ClearQueue { session } => {
                self.session(&session)?;
                self.sessions.clear_queue(&session);
                Ok(Response::Ack)
            }
            Request::EditQueuedMessage { session, id, text } => {
                self.session(&session)?;
                self.sessions
                    .edit_queued_message(&session, id, text)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RemoveQueuedMessage { session, id } => {
                self.session(&session)?;
                self.sessions
                    .remove_queued_message(&session, id)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::MoveQueuedMessage { session, id, index } => {
                self.session(&session)?;
                self.sessions
                    .move_queued_message(&session, id, index as usize)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::SendQueuedMessageNow { session, id } => {
                self.session(&session)?;
                self.sessions
                    .send_queued_message_now(&session, id)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::CompactSession { session } => self.compact_session(&session),
            Request::RespondToAgent {
                session,
                request_id,
                response,
            } => {
                self.session(&session)?;
                self.sessions
                    .respond(&session, &request_id, &response)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RenameSession { session, title } => {
                if !session::rename(&self.conn(), &session, &title).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no session with id {session}")));
                }
                Ok(Response::Ack)
            }
            Request::RemoveSession { session } => {
                let stored = self.session(&session)?;
                // Whatever is running for it has to go first, or the daemon
                // keeps feeding a transcript that no longer exists.
                self.sessions.cancel(&session);
                if !session::remove(&self.conn(), &session).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no session with id {session}")));
                }
                self.forget_suggestion(&session);
                self.events.emit(DaemonEvent::SessionStateChanged {
                    session,
                    state: SessionState::Cancelled,
                });
                if let Some((project, _)) = stored.workspace.parts() {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
                Ok(Response::Ack)
            }
            Request::ForkSession {
                session,
                after,
                agent,
                model,
                account,
            } => self.fork_session(&session, after, agent.as_deref(), model, account, false),
            Request::EditPrompt { session, seq, text } => self.edit_prompt(&session, seq, text),
            Request::CliSessions { workspace } => {
                let found = self.cli_sessions(&workspace, crate::cli_sessions::LIST_LIMIT)?;
                Ok(Response::CliSessions {
                    sessions: found.into_iter().map(|found| found.session).collect(),
                })
            }
            Request::CliDirectories => self.cli_directories(),
            Request::ImportCliSessions { project, days } => {
                self.import_cli_sessions(&project, days)
            }
            Request::SyncCliSession { session } => {
                let stored = self.session(&session)?;
                if self.sessions.is_running(&session) {
                    return Ok(Response::CliSynced { added: 0 });
                }
                Ok(Response::CliSynced {
                    added: self.catch_up(&stored)?,
                })
            }
            Request::ResumeCommand { session } => Ok(Response::ResumeCommand {
                command: self.resume_command(&session)?,
            }),
            Request::OpenSessionInCli {
                session,
                rows,
                cols,
            } => self.open_in_cli(&session, rows, cols),
            Request::AdoptCliSession {
                workspace,
                agent,
                vendor_session_id,
            } => self.adopt_cli_session(&workspace, &agent, &vendor_session_id),
            Request::FindSessions { query, limit } => Ok(Response::Sessions {
                sessions: session::find_by_title(&self.conn(), &query, limit.unwrap_or(20))
                    .map_err(failed)?,
            }),
            Request::SimilarState => Ok(Response::SimilarState {
                state: self.similar.state(),
            }),
            Request::SearchSessions {
                workspace,
                query,
                limit,
            } => Ok(Response::SessionMatches {
                matches: session::search(
                    &self.conn(),
                    workspace.as_ref(),
                    &query,
                    limit.unwrap_or(50),
                )
                .map_err(failed)?,
            }),
            Request::CancelSession { session } => {
                self.session(&session)?;
                self.sessions.cancel(&session);
                self.end_watches_of(&session);
                Ok(Response::Ack)
            }
            Request::SessionTranscriptTail {
                session,
                before,
                limit,
            } => {
                self.session(&session)?;
                Ok(Response::Transcript {
                    entries: session::transcript_tail(
                        &self.conn(),
                        &session,
                        before,
                        limit.min(5_000),
                    )
                    .map_err(failed)?,
                })
            }
            Request::SessionTranscript {
                session,
                after,
                limit,
            } => {
                self.session(&session)?;
                Ok(Response::Transcript {
                    entries: session::transcript(&self.conn(), &session, after, limit)
                        .map_err(failed)?,
                })
            }

            Request::StageFile {
                workspace,
                path,
                staged,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                if staged {
                    git::stage(&worktree.path, &path).map_err(failed)?;
                } else {
                    git::unstage(&worktree.path, &path).map_err(failed)?;
                }
                Ok(Response::Ack)
            }
            Request::StageHunk {
                workspace,
                path,
                header,
                staged,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                git::stage_hunk(&worktree.path, &path, &header, staged).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RevertHunk {
                workspace,
                path,
                header,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                git::revert_hunk(&worktree.path, &path, &header).map_err(failed)?;
                self.events.emit(DaemonEvent::WorkspacesChanged {
                    project: worktree.project.clone(),
                });
                Ok(Response::Ack)
            }
            Request::RevertFile { workspace, path } => {
                let worktree = self.checkout_of(&workspace)?;
                git::revert_file(&worktree.path, &path).map_err(failed)?;
                // The file is back to what it was, so the sidebar's count of
                // what is uncommitted is stale.
                self.events.emit(DaemonEvent::WorkspacesChanged {
                    project: worktree.project.clone(),
                });
                Ok(Response::Ack)
            }
            Request::ListNotes {
                project,
                query,
                tag,
            } => Ok(Response::Notes {
                notes: crate::notes::list(
                    &self.conn(),
                    project.as_ref(),
                    query.as_deref(),
                    tag.as_deref(),
                )
                .map_err(failed)?,
            }),
            Request::SaveNote {
                id,
                project,
                title,
                body,
                tags,
            } => Ok(Response::Note {
                note: crate::notes::save(
                    &self.conn(),
                    id.as_deref(),
                    project.as_ref(),
                    &title,
                    &body,
                    tags.as_deref(),
                    now(),
                )
                .map_err(failed)?,
            }),
            Request::ListQuickCommands { project } => Ok(Response::QuickCommands {
                commands: crate::quick_commands::list(&self.conn(), project.as_ref())
                    .map_err(failed)?,
            }),
            Request::SaveQuickCommand {
                id,
                project,
                name,
                kind,
                body,
            } => Ok(Response::QuickCommand {
                command: crate::quick_commands::save(
                    &self.conn(),
                    id.as_deref(),
                    project.as_ref(),
                    &name,
                    kind,
                    &body,
                )
                .map_err(failed)?,
            }),
            Request::RemoveQuickCommand { id } => {
                crate::quick_commands::remove(&self.conn(), &id).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RunQuickCommand {
                workspace,
                id,
                rows,
                cols,
            } => {
                let worktree = self.worktree(&workspace)?;
                let command = crate::quick_commands::get(&self.conn(), &id)
                    .map_err(failed)?
                    .ok_or_else(|| RpcError::not_found(format!("no quick command with id {id}")))?;
                if command.kind != ginka_protocol::model::QuickCommandKind::Shell {
                    return Err(RpcError::failed(
                        "a prompt is sent to the conversation, not run in a terminal",
                    ));
                }
                let terminal = self
                    .terminals
                    .open_command(
                        &workspace,
                        &worktree.path,
                        crate::terminal::TerminalCommand {
                            program: std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
                            args: crate::quick_commands::shell_args(&command.body),
                            env: Vec::new(),
                            title: command.name.clone(),
                            on_exit: None,
                        },
                        rows,
                        cols,
                    )
                    .map_err(failed)?;
                Ok(Response::Terminal { terminal })
            }
            Request::DaemonSettings => {
                let mut value = serde_json::to_value(&self.settings).map_err(failed)?;
                redact_secrets(&mut value);
                Ok(Response::DaemonSettings {
                    json: serde_json::to_string_pretty(&value).map_err(failed)?,
                })
            }
            Request::ListProviderSettings => Ok(Response::ProviderSettings {
                providers: Registry::with_defaults()
                    .ids()
                    .into_iter()
                    .filter_map(ProviderKind::parse)
                    .map(|provider| ProviderSetting {
                        provider,
                        enabled: self.settings.is_enabled(provider),
                        program: self
                            .settings
                            .binary_override(provider)
                            .map(|path| path.to_string_lossy().into_owned()),
                    })
                    .collect(),
            }),
            Request::UpdateProviderSettings {
                provider,
                enabled,
                program,
                clear_program,
            } => {
                if program.is_some() && clear_program {
                    return Err(RpcError::failed("program and clear_program conflict"));
                }
                if program
                    .as_ref()
                    .is_some_and(|program| program.trim().is_empty())
                {
                    return Err(RpcError::failed("program must not be empty"));
                }
                if !Registry::with_defaults().ids().contains(&provider.as_str()) {
                    return Err(RpcError::failed(format!(
                        "{} is not a shipped provider",
                        provider.as_str()
                    )));
                }
                let mut settings = self.settings.clone();
                if let Some(enabled) = enabled {
                    settings.set_enabled(provider, enabled);
                }
                if clear_program {
                    settings.set_binary_override(provider, None);
                } else if let Some(program) = program {
                    settings.set_binary_override(provider, Some(std::path::PathBuf::from(program)));
                }
                crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
                self.take_settings(settings);
                Ok(Response::Ack)
            }
            Request::UpdateDaemonSettings { key, value } => {
                let value: serde_json::Value = serde_json::from_str(&value).map_err(|error| {
                    RpcError::failed(format!("{key}: the value is not JSON ({error})"))
                })?;
                let mut current = serde_json::to_value(&self.settings).map_err(failed)?;
                let fields = current
                    .as_object_mut()
                    .ok_or_else(|| RpcError::failed("the settings are not an object"))?;
                if !fields.contains_key(&key) {
                    return Err(RpcError::failed(format!(
                        "there is no setting called {key}"
                    )));
                }
                fields.insert(key.clone(), value);
                let settings: crate::settings::DaemonSettings = serde_json::from_value(current)
                    .map_err(|error| RpcError::failed(format!("{key}: {error}")))?;
                crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
                self.take_settings(settings);
                Ok(Response::Ack)
            }
            Request::RecordBrowserVisit {
                workspace,
                url,
                title,
            } => {
                crate::browser_history::record(
                    &self.conn(),
                    &workspace,
                    &url,
                    title.as_deref(),
                    now(),
                )
                .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::TakeBrowserAsk { ask } => {
                if self.browser_calls.take(&ask) {
                    Ok(Response::Ack)
                } else {
                    Err(RpcError::failed("that ask is taken or over"))
                }
            }
            Request::AnswerBrowserAsk { ask, page, error } => {
                // An asker who gave up is not the window's problem.
                self.browser_calls.answer(
                    &ask,
                    page.ok_or_else(|| {
                        error.unwrap_or_else(|| "the browser could not do that".into())
                    }),
                );
                Ok(Response::Ack)
            }
            Request::BrowserSuggestions {
                workspace,
                query,
                limit,
            } => {
                let pages = crate::browser_history::suggestions(
                    &self.conn(),
                    &workspace,
                    &query,
                    now(),
                    limit.unwrap_or(8).min(50) as usize,
                )
                .map_err(failed)?
                .into_iter()
                .map(|visited| ginka_protocol::model::VisitedPage {
                    url: visited.url,
                    title: visited.title,
                    visits: visited.visits,
                    last_visited_at: visited.last_visited_at,
                })
                .collect();
                Ok(Response::BrowserSuggestions { pages })
            }
            Request::InstallBundledSkills { force } => {
                let home = self
                    .home()
                    .ok_or_else(|| RpcError::failed("the daemon has no home directory"))?;
                let mut results = Vec::new();
                // The two whose agents Ginka runs, and whose skills directory
                // each of them reads.
                for relative in [".claude/skills", ".codex/skills"] {
                    let root = home.join(relative);
                    for (name, outcome) in
                        crate::skills::install_bundled(&root, force).map_err(failed)?
                    {
                        results.push(ginka_protocol::model::BundledSkillInstall {
                            name: name.to_string(),
                            path: root
                                .join(name)
                                .join(crate::skills::SKILL_FILE)
                                .display()
                                .to_string(),
                            outcome: match outcome {
                                crate::skills::Installed::Written => "written",
                                crate::skills::Installed::Unchanged => "unchanged",
                                crate::skills::Installed::Kept => "kept",
                            }
                            .to_string(),
                        });
                    }
                }
                Ok(Response::BundledSkillsInstalled { results })
            }
            Request::ListCronJobs { project } => Ok(Response::CronJobs {
                jobs: crate::cron::list(&self.conn(), project.as_ref()).map_err(failed)?,
            }),
            Request::SaveCronJob {
                id,
                project,
                workspace,
                session,
                name,
                schedule,
                via,
                agent,
                body,
                precheck,
                enabled,
            } => {
                self.project(&project)?;
                if let Some(workspace) = &workspace
                    && self.worktree(workspace)?.project != project
                {
                    return Err(RpcError::failed(format!(
                        "{workspace} is not a workspace of {project}"
                    )));
                }
                // A reminder continues a conversation of this project, on the
                // agent that conversation already has.
                let (workspace, agent) = match &session {
                    Some(target) => {
                        let stored = self.session(target)?;
                        if stored.workspace.parts().map(|(owner, _)| owner) != Some(project.clone())
                        {
                            return Err(RpcError::failed(format!(
                                "conversation {target} is not in {project}"
                            )));
                        }
                        (Some(stored.workspace), Some(stored.agent))
                    }
                    None => (workspace, agent),
                };
                if let Some(agent) = &agent
                    && via == ginka_protocol::model::CronVia::Chat
                    && self.drivers.get(agent).is_none()
                {
                    return Err(RpcError::failed(format!("no agent named {agent}")));
                }
                let draft = crate::cron::Draft {
                    project,
                    workspace,
                    session,
                    name,
                    schedule,
                    via,
                    agent,
                    body,
                    precheck,
                    enabled,
                };
                let job =
                    crate::cron::save(&self.conn(), id, &draft, chrono::Utc::now().timestamp())
                        .map_err(failed)?;
                Ok(Response::CronJob { job })
            }
            Request::RemoveCronJob { id } => {
                crate::cron::remove(&self.conn(), id).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RunCronJob { id } => {
                let job = crate::cron::get(&self.conn(), id)
                    .map_err(failed)?
                    .ok_or_else(|| RpcError::not_found(format!("no scheduled job with id {id}")))?;
                self.fire_cron(&job);
                let job = crate::cron::get(&self.conn(), id)
                    .map_err(failed)?
                    .ok_or_else(|| RpcError::not_found(format!("no scheduled job with id {id}")))?;
                Ok(Response::CronJob { job })
            }
            Request::CronRuns { id, limit } => Ok(Response::CronRuns {
                runs: crate::cron::runs(&self.conn(), id, limit.unwrap_or(50).min(500))
                    .map_err(failed)?,
            }),
            Request::RemoveNote { id } => {
                crate::notes::remove(&self.conn(), &id).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::RaiseTicket {
                workspace,
                from_session,
                title,
                summary,
                prompt,
            } => self.raise_ticket(workspace, from_session, &title, &summary, &prompt),
            Request::ListTickets { workspace, all } => Ok(Response::Tickets {
                tickets: crate::tickets::list(&self.conn(), workspace.as_ref(), all)
                    .map_err(failed)?,
            }),
            Request::StartTicket {
                ticket,
                agent,
                branch,
            } => self.start_ticket(&ticket, agent, branch),
            Request::DismissTicket { ticket } => {
                let ticket = crate::tickets::close(
                    &self.conn(),
                    &ticket,
                    ginka_protocol::model::TicketState::Dismissed,
                    None,
                    now(),
                )
                .map_err(failed)?;
                self.events.emit(DaemonEvent::TicketsChanged {
                    workspace: ticket.workspace,
                });
                Ok(Response::Ack)
            }
            Request::MessageSession { from, to, text } => self.message_session(&from, &to, &text),
            Request::SlashCommands {
                workspace,
                session,
                query,
            } => {
                let found = self.slash_commands(&workspace, session.as_ref())?;
                Ok(Response::Commands {
                    commands: crate::commands::search(&found, query.as_deref().unwrap_or_default()),
                })
            }
            Request::IndexWorkspace {
                workspace,
                rows,
                cols,
            } => {
                let worktree = self.worktree(&workspace)?;
                let zg = crate::tools::on_path("zg").ok_or_else(|| {
                    RpcError::failed(
                        "zg is not installed; `npm install -g @zvec/zvec-grep` puts it on PATH",
                    )
                })?;
                let terminal = self
                    .terminals
                    .open_command(
                        &workspace,
                        &worktree.path,
                        crate::terminal::TerminalCommand {
                            program: zg.to_string_lossy().into_owned(),
                            args: vec!["index".to_string()],
                            env: Vec::new(),
                            title: "zg index".to_string(),
                            on_exit: None,
                        },
                        rows,
                        cols,
                    )
                    .map_err(failed)?;
                Ok(Response::Terminal { terminal })
            }
            Request::GenerateCommitMessage {
                workspace,
                generation_id,
                agent,
                staged,
                paths,
            } => self.generate_commit_message(
                workspace,
                generation_id,
                agent.as_deref(),
                staged,
                paths,
            ),
            Request::SuggestPrompt { session } => self.suggest_prompt(session),
            Request::CreateGeneratedPullRequest {
                workspace,
                draft,
                agent,
            } => self.create_generated_pull_request(workspace, agent.as_deref(), draft),
            Request::SetStackedOn { workspace, on } => self.set_stacked_on(&workspace, on.as_ref()),
            Request::ListBranches { workspace } => {
                let worktree = self.checkout_of(&workspace)?;
                Ok(Response::Branches {
                    branches: git::list_branches(&worktree.path).map_err(failed)?,
                })
            }
            Request::ListSkills {
                project,
                workspace,
                query,
            } => {
                let catalog = match &workspace {
                    Some(workspace) => {
                        let worktree = self.worktree(workspace)?;
                        crate::skills::discover(&self.skill_roots(&worktree)).map_err(failed)?
                    }
                    None => self.skills(project.as_ref())?,
                };
                Ok(Response::Skills {
                    skills: match &query {
                        Some(query) => crate::skill_calls::callable(&catalog.skills, query),
                        None => catalog.skills,
                    },
                    truncated: catalog.truncated,
                })
            }
            Request::SetSkillEnabled {
                name,
                enabled,
                project,
            } => {
                let catalog = self.skills(project.as_ref())?;
                let skill = catalog
                    .skills
                    .iter()
                    .find(|skill| skill.name == name)
                    .ok_or_else(|| RpcError::not_found(format!("no skill named {name}")))?;
                crate::skills::set_enabled(skill, enabled).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::CreateSkill {
                name,
                description,
                body,
                project,
            } => {
                let base = match project {
                    Some(project) => self.project(&project)?.path,
                    None => self
                        .home()
                        .ok_or_else(|| RpcError::not_found("home directory unavailable"))?,
                };
                crate::skills::create(&base.join(".agents/skills"), &name, &description, &body)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::ComposerDraft { workspace } => Ok(Response::Draft {
                text: session::draft(&self.conn(), &workspace).map_err(failed)?,
            }),
            Request::SaveComposerDraft { workspace, text } => {
                session::set_draft(&self.conn(), &workspace, &text, now()).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::Usage { days, models } => {
                let days = days.unwrap_or(30);
                // Read before the connection is held: it asks the database too.
                let folders = self.project_folders();
                let rates = self.rates_with_own();
                let conn = self.conn();
                let report = crate::usage::report(&conn, days, rates.as_ref(), &folders, &models)
                    .map_err(failed)?;
                Ok(Response::Usage {
                    by_day: report.by_day,
                    by_agent: report.by_agent,
                    by_account: report.by_account,
                    plans: crate::usage::plans(&conn).map_err(failed)?,
                    rates_fetched_at: self.rates.as_ref().map(|rates| rates.fetched_at),
                    by_model: report.by_model,
                    models: report.models,
                    by_project: report.by_project,
                })
            }
            Request::AddReviewComment {
                workspace,
                path,
                line,
                end_line,
                side,
                text,
            } => {
                self.checkout_of(&workspace)?;
                if text.trim().is_empty() {
                    return Err(RpcError::failed(
                        "a comment with nothing in it says nothing",
                    ));
                }
                crate::comments::add(
                    &self.conn(),
                    &workspace,
                    &path,
                    line,
                    end_line,
                    side,
                    &text,
                    now(),
                )
                .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::ListReviewComments { workspace } => Ok(Response::ReviewComments {
                comments: crate::comments::list(&self.conn(), &workspace).map_err(failed)?,
            }),
            Request::RemoveReviewComment { comment } => {
                if !crate::comments::remove(&self.conn(), &comment).map_err(failed)? {
                    return Err(RpcError::not_found(format!("no comment with id {comment}")));
                }
                Ok(Response::Ack)
            }
            Request::ResolveConflicts { workspace, agent } => {
                let worktree = self.checkout_of(&workspace)?;
                let conflicts = crate::conflicts::read(&worktree.path).map_err(failed)?;
                if conflicts.paths.is_empty() {
                    return Err(RpcError::failed(format!(
                        "nothing is conflicted in {workspace}"
                    )));
                }
                let prompt = in_checkout(&worktree, crate::conflicts::prompt(&conflicts));
                self.hand_to_agent(workspace.workspace(), agent, prompt)
            }
            Request::ImageDiff {
                workspace,
                source,
                path,
                old_path,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                let old_path = old_path.as_deref();
                // Sources that name a checkpoint or a base are resolved to
                // commits here, where the database and the project are.
                let between = |from: &str, to: Option<&str>| {
                    crate::image_diff::sides_between(&worktree.path, from, to, &path, old_path)
                        .map_err(failed)
                };
                let (before, after) = match &source {
                    ChangeSource::Turn { checkpoint } => {
                        let pair = checkpoint::turn_commits(&self.conn(), checkpoint)
                            .map_err(failed)?
                            .ok_or_else(|| {
                                RpcError::not_found(format!(
                                    "checkpoint {} has no saved turn start",
                                    checkpoint.0
                                ))
                            })?;
                        between(&pair.0, Some(&pair.1))?
                    }
                    ChangeSource::SinceCheckpoint { checkpoint } => {
                        let stored = checkpoint::get(&self.conn(), checkpoint)
                            .map_err(failed)?
                            .filter(|stored| stored.workspace == workspace)
                            .ok_or_else(|| {
                                RpcError::not_found(format!(
                                    "no checkpoint with id {}",
                                    checkpoint.0
                                ))
                            })?;
                        between(&stored.commit, None)?
                    }
                    ChangeSource::Branch { base } => {
                        let base = self.base_of(&worktree, base.as_deref())?;
                        let fork = base.fork(&worktree.path).map_err(failed)?;
                        between(&fork, None)?
                    }
                    other => crate::image_diff::sides(&worktree.path, other, &path, old_path)
                        .map_err(failed)?,
                };
                Ok(Response::ImageDiff { before, after })
            }
            Request::ListMcpServers { workspace } => {
                let project = match &workspace {
                    Some(workspace) => Some(self.worktree(workspace)?.path),
                    None => None,
                };
                let home = dirs::home_dir()
                    .ok_or_else(|| RpcError::failed("there is no home directory to read"))?;
                let mut servers = crate::mcp_inventory::for_every_agent(&self.settings.tools);
                servers.extend(crate::mcp_inventory::discover(&home, project.as_deref()));
                Ok(Response::McpServers { servers })
            }
            Request::AddMcpServer { spec, .. } if spec.provider == EVERY_AGENT => {
                self.change_tools(|tools| crate::mcp_inventory::add_for_every_agent(tools, &spec))
            }
            Request::RemoveMcpServer { provider, name, .. } if provider == EVERY_AGENT => self
                .change_tools(|tools| crate::mcp_inventory::remove_for_every_agent(tools, &name)),
            Request::AddMcpServer { workspace, spec } => {
                let args = crate::mcp_inventory::add_args(&spec).map_err(RpcError::failed)?;
                self.run_vendor_mcp(&spec.provider, workspace.as_ref(), spec.scope, &args)?;
                Ok(Response::Ack)
            }
            Request::RemoveMcpServer {
                workspace,
                provider,
                name,
                scope,
            } => {
                let args = crate::mcp_inventory::remove_args(&provider, &name, scope)
                    .map_err(RpcError::failed)?;
                self.run_vendor_mcp(
                    &provider,
                    workspace.as_ref(),
                    scope.unwrap_or(ginka_protocol::model::McpScope::User),
                    &args,
                )?;
                Ok(Response::Ack)
            }
            Request::FixCommitFailure {
                workspace,
                message,
                output,
                agent,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                if output.trim().is_empty() {
                    return Err(RpcError::failed("there is no failure to hand over"));
                }
                let staged = crate::commit_failure::staged_paths(&worktree.path).map_err(failed)?;
                let prompt = crate::commit_failure::prompt(&message, &output, &staged);
                let prompt = in_checkout(&worktree, prompt);
                self.hand_to_agent(workspace.workspace(), agent, prompt)
            }
            Request::SendReviewComments { workspace, session } => {
                let comments = crate::comments::list(&self.conn(), &workspace).map_err(failed)?;
                if comments.is_empty() {
                    return Err(RpcError::failed("there are no comments to send"));
                }
                let worktree = self.checkout_of(&workspace)?;
                let message = in_checkout(&worktree, crate::comments::compose(&comments));
                self.send_message(&session, message)?;
                // Cleared only once the agent has them: a batch that vanished
                // into a failed send would be a review done twice.
                crate::comments::clear(&self.conn(), &workspace).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::ListCheckpoints { workspace } => {
                self.checkout_of(&workspace)?;
                Ok(Response::Checkpoints {
                    checkpoints: checkpoint::list(&self.conn(), &workspace).map_err(failed)?,
                })
            }

            Request::UploadAttachment { name, data_base64 } => {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(data_base64.trim())
                    .map_err(|error| {
                        RpcError::malformed(format!("attachment is not valid base64: {error}"))
                    })?;
                let stored = crate::attachment::AttachmentStore::new(self.paths.attachments())
                    .put(&name, &bytes)
                    .map_err(failed)?;
                Ok(Response::Attachment {
                    attachment: ginka_protocol::model::Attachment {
                        reference: stored.reference,
                        name: stored.name,
                        bytes: stored.bytes,
                    },
                })
            }
            Request::ReadAttachmentImage { reference } => {
                let store = crate::attachment::AttachmentStore::new(self.paths.attachments());
                let image = store
                    .path_of(&reference)
                    .and_then(|path| std::fs::symlink_metadata(path).ok())
                    .filter(|metadata| {
                        metadata.file_type().is_file()
                            && metadata.len() <= crate::files::IMAGE_PREVIEW_LIMIT as u64
                    })
                    .and_then(|_| store.read(&reference).ok().flatten())
                    .and_then(|bytes| crate::files::preview_image(&bytes));
                Ok(Response::AttachmentImage { image })
            }

            Request::OpenTerminal {
                workspace,
                rows,
                cols,
            } => {
                let worktree = self.worktree(&workspace)?;
                let terminal = self
                    .terminals
                    .open(&workspace, &worktree.path, rows, cols)
                    .map_err(failed)?;
                Ok(Response::Terminal { terminal })
            }
            Request::ReadFile { workspace, path } => {
                let worktree = self.checkout_of(&workspace)?;
                Ok(Response::FileContent {
                    file: crate::files::read(&worktree.path, &path).map_err(failed)?,
                })
            }
            Request::OpenExternalEditor {
                workspace,
                path,
                line,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                crate::external_editor::open(&worktree.path, &path, line).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::WriteFile {
                workspace,
                path,
                text,
                expected_revision,
            } => {
                let worktree = self.checkout_of(&workspace)?;
                Ok(Response::FileContent {
                    file: crate::files::write(&worktree.path, &path, &text, &expected_revision)
                        .map_err(failed)?,
                })
            }
            Request::WorkspaceTerminals { workspace } => Ok(Response::Terminals {
                terminals: self.terminals.list(&workspace),
            }),
            Request::TerminalHistory { terminal } => {
                // A terminal that has closed is one the client is asking about
                // because it has not heard yet, which is a `not found` rather
                // than a failure.
                let history = self
                    .terminals
                    .history(&terminal)
                    .map_err(|error| RpcError::not_found(error.to_string()))?;
                Ok(Response::TerminalHistory {
                    data: history.data,
                    sizes: history.sizes,
                })
            }
            Request::WriteTerminal { terminal, data } => {
                self.terminals.write(&terminal, &data).map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::ResizeTerminal {
                terminal,
                rows,
                cols,
            } => {
                self.terminals
                    .resize(&terminal, rows, cols)
                    .map_err(failed)?;
                Ok(Response::Ack)
            }
            Request::CloseTerminal { terminal } => {
                self.terminals.close(&terminal).map_err(failed)?;
                Ok(Response::Ack)
            }

            Request::ListConnectors => Ok(Response::Connectors {
                connectors: self.connector_states(),
            }),
            Request::AllowConnectorSender { connector, sender } => {
                if connector != connector::SLACK {
                    return Err(RpcError::not_found(format!(
                        "no connector named {connector}; this build has: {}",
                        connector::SLACK
                    )));
                }
                let sender = sender.trim().to_string();
                if sender.is_empty() {
                    return Err(RpcError::failed("a sender id is needed"));
                }
                let slack = self.settings.connectors.slack.get_or_insert_default();
                if !slack.allowed_users.contains(&sender) {
                    slack.allowed_users.push(sender);
                }
                self.save_settings()?;
                for hosted in &self.connectors {
                    hosted.reload(&self.settings.connectors);
                    self.events.emit(DaemonEvent::ConnectorStateChanged {
                        state: hosted.state(),
                    });
                }
                Ok(Response::Ack)
            }
            Request::TestConnector { connector, channel } => {
                let hosted = self
                    .connectors
                    .iter()
                    .find(|hosted| hosted.id() == connector)
                    .ok_or_else(|| {
                        RpcError::not_found(format!("connector {connector} is not running"))
                    })?;
                hosted.test(&channel).map_err(failed)?;
                Ok(Response::Ack)
            }

            Request::Shutdown => {
                // The transport is listening for this: it is the one event a
                // client cannot poll for after the fact.
                self.events.emit(DaemonEvent::Shutdown);
                Ok(Response::Ack)
            }
        }
    }

    /// Every connector this build knows, running or not.
    fn connector_states(&self) -> Vec<ginka_protocol::model::ConnectorState> {
        let mut states: Vec<ginka_protocol::model::ConnectorState> = self
            .connectors
            .iter()
            .map(|hosted| hosted.state())
            .collect();
        if !states.iter().any(|state| state.id == connector::SLACK) {
            states.push(connector::unconfigured_state(
                connector::SLACK,
                &self.settings.connectors,
            ));
        }
        states
    }

    /// What each agent CLI says about itself, from the last probe or a new one.
    fn agents(&mut self) -> Vec<AgentStatus> {
        let fresh = self
            .agents
            .as_ref()
            .is_some_and(|(taken, _)| taken.elapsed() < AGENT_PROBE_TTL);
        if !fresh {
            let probed = crate::driver::probe::probe_all(&self.drivers);
            self.agents = Some((std::time::Instant::now(), probed));
        }
        let mut agents = self
            .agents
            .as_ref()
            .map(|(_, agents)| agents.clone())
            .unwrap_or_default();
        let mut unknown = Vec::new();
        for status in &mut agents {
            let Some(driver) = self.drivers.get(&status.id).filter(|d| d.learns_models()) else {
                continue;
            };
            match crate::agent_models::known(&self.conn(), &status.id) {
                Ok(Some(models)) => status.models = models,
                Ok(None) if status.installed => unknown.push(driver),
                Ok(None) => {}
                Err(error) => tracing::warn!(%error, "could not read an agent's models"),
            }
        }
        if let Some(asked) = &mut self.asked_for_models {
            unknown.retain(|driver| asked.insert(driver.id().to_string()));
            self.ask_for_models(unknown);
        }
        for status in &mut agents {
            if let Some(added) = self.settings.added_models.get(&status.id) {
                // An agent that tells its models' levels as it goes will tell
                // these too; of the others, what the default takes is likely.
                let learns = self
                    .drivers
                    .get(&status.id)
                    .is_some_and(|driver| driver.learns_models());
                crate::agent_models::add(&mut status.models, added, !learns);
            }
            if let Some(favorites) = self.settings.favorite_models.get(&status.id) {
                for model in &mut status.models {
                    model.favorite = favorites.contains(&model.id);
                }
            }
        }
        agents
    }

    /// Whether the user added `model` to what `agent` offers.
    fn is_added_model(&self, agent: &str, model: Option<&str>) -> bool {
        let added = self.settings.added_models.get(agent);
        added
            .zip(model)
            .is_some_and(|(added, model)| added.contains(model))
    }

    /// Ask each of these agents for its models, one after another, away from
    /// the requests being served. Clients hear of what is learned.
    fn ask_for_models(&self, drivers: Vec<Arc<dyn crate::driver::AgentDriver>>) {
        if drivers.is_empty() {
            return;
        }
        // A folder of Ginka's own: an agent may read the one it is opened in.
        let cwd = self.paths.root().join("agent-models");
        let (conn, events) = (self.conn.clone(), self.events.clone());
        std::thread::spawn(move || {
            if let Err(error) = std::fs::create_dir_all(&cwd) {
                tracing::warn!(%error, "could not make a folder to ask agents in");
                return;
            }
            for driver in drivers {
                let Some(seen) = crate::agent_models::ask(driver.as_ref(), &cwd) else {
                    continue;
                };
                let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                let learned = crate::agent_models::learn(&conn, driver.id(), seen);
                drop(conn);
                match learned {
                    Ok(true) => events.emit(DaemonEvent::AgentsChanged),
                    Ok(false) => {}
                    Err(error) => tracing::warn!(%error, "could not keep an agent's models"),
                }
            }
        });
    }

    /// Every account, with what the vendor last said about each being signed
    /// in — from the last probe, or a new one.
    fn accounts(&mut self) -> Vec<ginka_protocol::model::Account> {
        let stale = self
            .accounts_stale
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        let fresh = !stale
            && self
                .accounts
                .as_ref()
                .is_some_and(|(taken, _)| taken.elapsed() < AGENT_PROBE_TTL);
        if !fresh {
            let mut accounts = crate::account::list(&self.settings, &self.paths, &self.drivers);
            for account in &mut accounts {
                let Some(driver) = self.drivers.get(account.provider.as_str()) else {
                    continue;
                };
                // An account whose links cannot be made is still listed; what
                // is wrong is said when something is started on it.
                let env = self
                    .account_layer(driver.as_ref(), &account.id)
                    .unwrap_or_else(|_| {
                        crate::account::env_layer(
                            &self.settings,
                            &self.paths,
                            &account.id,
                            driver.home_variable(),
                        )
                    });
                if let Some((signed_in, identity)) =
                    crate::driver::probe::probe_login(driver.as_ref(), &env)
                {
                    account.signed_in = Some(signed_in);
                    account.identity = identity;
                }
            }
            self.accounts = Some((std::time::Instant::now(), accounts));
        }
        self.accounts
            .as_ref()
            .map(|(_, accounts)| accounts.clone())
            .unwrap_or_default()
    }

    /// The driver an account runs on, and the environment that points the
    /// driver's CLI at the account (`docs/accounts.md` §4).
    fn account_env(&self, account: &ginka_protocol::AccountId) -> Result<AccountRuntime, RpcError> {
        let provider =
            crate::account::provider_of(&self.settings, account).map_err(account_error)?;
        let driver = self.driver(&provider)?;
        let env = self.account_layer(driver.as_ref(), account)?;
        Ok((driver, env))
    }

    /// The environment of a process started on an account, with the links of
    /// a shared one brought up to date first ([`crate::account::prepare`]).
    fn account_layer(
        &self,
        driver: &dyn crate::driver::AgentDriver,
        account: &ginka_protocol::AccountId,
    ) -> Result<Vec<(String, String)>, RpcError> {
        crate::account::prepare(
            &self.settings,
            &self.paths,
            account,
            driver,
            self.default_home(driver).as_deref(),
        )
        .map_err(account_error)
    }

    /// The directory a provider's default login is in, for a provider whose
    /// logins can share: the one its settings name, else the vendor's own.
    fn default_home(&self, driver: &dyn crate::driver::AgentDriver) -> Option<std::path::PathBuf> {
        let shape = driver.shared_state()?;
        // Ginka's own agent is kept with Ginka's own state, wherever that is.
        let ours = (driver.id() == ginka_protocol::ProviderKind::Ginka.as_str())
            .then(|| self.paths.root().join("agent"));
        let configured = driver.home_variable().and_then(|variable| {
            self.settings
                .agents
                .get(driver.id())
                .and_then(|agent| agent.env.get(variable))
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from)
        });
        configured
            .or(ours)
            .or_else(|| self.cli_roots().of(driver.id()).cloned())
            .or_else(|| dirs::home_dir().map(|home| home.join(shape.default_dir)))
    }

    /// The directory an account's conversations are kept under.
    fn account_home(
        &self,
        driver: &dyn crate::driver::AgentDriver,
        account: &ginka_protocol::AccountId,
    ) -> Option<std::path::PathBuf> {
        if account.is_default() {
            self.default_home(driver)
        } else {
            Some(crate::account::home(&self.settings, &self.paths, account))
        }
    }

    /// Whether a thread begun on one login can be resumed on the other: they
    /// are the same login, or keep their conversations in the same place.
    fn shares_threads(
        &self,
        driver: &dyn crate::driver::AgentDriver,
        one: &ginka_protocol::AccountId,
        other: &ginka_protocol::AccountId,
    ) -> bool {
        if one == other {
            return true;
        }
        let Some(shape) = driver.shared_state() else {
            return false;
        };
        let store = |account| {
            // Resolved after the links are made, so an account added to the
            // settings by hand counts from the first time it is asked about.
            self.account_layer(driver, account).ok()?;
            crate::account::share::thread_store(&shape, &self.account_home(driver, account)?)
        };
        let one = store(one);
        one.is_some() && one == store(other)
    }

    /// Every place the vendors' CLIs keep conversations, each once, with the
    /// login one found there should be resumed on: the provider's active
    /// login where it sees the same conversations, else the first that does.
    fn cli_stores(&self) -> Vec<crate::cli_sessions::Store> {
        let mut stores = Vec::new();
        for id in self.drivers.ids() {
            let Some(driver) = self.drivers.get(id) else {
                continue;
            };
            let Some(shape) = driver.shared_state() else {
                continue;
            };
            let default = ginka_protocol::AccountId(id.to_string());
            let active =
                crate::account::resolve(&self.settings, id, None).unwrap_or(default.clone());
            let named = self
                .settings
                .accounts
                .iter()
                .filter(|(_, account)| account.provider.as_str() == id)
                .map(|(name, _)| ginka_protocol::AccountId(name.clone()));
            let mut seen = std::collections::HashSet::new();
            for account in [active, default].into_iter().chain(named) {
                let Some(home) = self.account_home(driver.as_ref(), &account) else {
                    continue;
                };
                // Nothing has been written where there is no directory yet.
                let Some(store) = crate::account::share::thread_store(&shape, &home) else {
                    continue;
                };
                if seen.insert(store) {
                    stores.push(crate::cli_sessions::Store {
                        agent: id.to_string(),
                        account,
                        home,
                    });
                }
            }
        }
        stores
    }

    /// Pass an API key on to an account's CLI, which is started for it and
    /// keeps it. Both the question whether it is signed in and the handing
    /// over wait for the CLI, so they are done with the service unlocked.
    fn set_account_key(
        &mut self,
        id: &ginka_protocol::AccountId,
        key: &ginka_protocol::model::ApiKey,
        replace: bool,
    ) -> Step {
        let prepared = (|| {
            let key = crate::account::key::checked(key).map_err(RpcError::failed)?;
            let (driver, env) = self.account_env(id)?;
            let handover = driver.key_handover().ok_or_else(|| {
                RpcError::failed(format!(
                    "{} takes no API key from another program; sign in with the CLI itself",
                    driver.display_name()
                ))
            })?;
            // The directories alone, as for a sign-in.
            let env = crate::account::without_own_variables(&self.settings, id, env);
            Ok((key, driver, handover, env))
        })();
        let (key, driver, handover, env) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Step::Done(Err(error)),
        };
        let id = id.clone();
        Step::Away(Box::new(move || {
            let signed_in = !replace
                && crate::driver::probe::probe_signed_in(driver.as_ref(), &env) == Some(true);
            let taken = if signed_in {
                Err(format!(
                    "{id} is signed in already, and the key would take the place of that sign-in; say `replace` to go ahead"
                ))
            } else {
                crate::account::key::hand_over(&handover, &env, &key)
            };
            Box::new(move |service: &mut Service| {
                taken.map_err(RpcError::failed)?;
                service.accounts = None;
                service.agents = None;
                service.events.emit(DaemonEvent::AccountsChanged);
                service.events.emit(DaemonEvent::AgentsChanged);
                Ok(Response::Ack)
            })
        }))
    }

    /// Keep what installing a registry agent came to, and run it from now on.
    fn registry_agent_installed(
        &mut self,
        id: String,
        agent: crate::settings::AcpAgentSettings,
    ) -> Result<Response, RpcError> {
        let mut settings = self.settings.clone();
        settings.acp_agents.insert(id.clone(), agent.clone());
        self.keep_registry_agents(settings)?;
        // Asked anew: another release may have other models.
        if let Some(asked) = &mut self.asked_for_models {
            asked.remove(&id);
        }
        // A turn goes on with the release it began with, whose files go the
        // next time the daemon starts.
        if !self.is_agent_working(&id)? {
            crate::acp_registry::prune(&self.paths.acp_agents(), &id, Some(&agent));
        }
        Ok(Response::Ack)
    }

    /// Forget an agent installed from the ACP registry, and delete it.
    fn remove_registry_agent(&mut self, id: &str) -> Result<Response, RpcError> {
        let mut settings = self.settings.clone();
        if settings.acp_agents.remove(id).is_none() {
            return Err(RpcError::not_found(format!(
                "{id} is not installed from the ACP registry"
            )));
        }
        if self.installing.contains(id) {
            return Err(RpcError::failed(format!("{id} is being installed")));
        }
        if self.is_agent_working(id)? {
            return Err(RpcError::failed(format!(
                "{id} is working in a conversation; stop it first"
            )));
        }
        self.keep_registry_agents(settings)?;
        crate::acp_registry::prune(&self.paths.acp_agents(), id, None);
        Ok(Response::Ack)
    }

    /// Save these settings, run with them, and say the agents changed.
    fn keep_registry_agents(
        &mut self,
        settings: crate::settings::DaemonSettings,
    ) -> Result<(), RpcError> {
        crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
        self.take_settings(settings);
        self.events.emit(DaemonEvent::AgentsChanged);
        Ok(())
    }

    /// Whether a turn of this agent is running.
    fn is_agent_working(&self, agent: &str) -> Result<bool, RpcError> {
        let sessions = session::list(&self.conn(), None).map_err(failed)?;
        Ok(sessions
            .iter()
            .any(|session| session.agent == *agent && self.sessions.is_running(&session.id)))
    }

    /// Sign in to a registry agent, in a terminal in the workspace's dock.
    /// The agent says how when it is asked, so what runs there is the `ginka`
    /// command, which asks it.
    fn login_registry_agent(
        &mut self,
        id: &str,
        workspace: &WorkspaceId,
        rows: u16,
        cols: u16,
    ) -> Result<Response, RpcError> {
        let worktree = self.worktree(workspace)?;
        let agent = self.settings.acp_agents.get(id).ok_or_else(|| {
            RpcError::not_found(format!("{id} is not installed from the ACP registry"))
        })?;
        let cli = self
            .cli
            .as_ref()
            .ok_or_else(|| RpcError::failed("the ginka command was not found beside the daemon"))?;
        let events = self.events.clone();
        let terminal = self
            .terminals
            .open_command(
                workspace,
                &worktree.path,
                crate::terminal::TerminalCommand {
                    program: cli.to_string_lossy().into_owned(),
                    args: vec![
                        "agents".into(),
                        "login".into(),
                        id.to_string(),
                        "--hold".into(),
                    ],
                    env: vec![(
                        "GINKA_HOME".into(),
                        self.paths.root().to_string_lossy().into_owned(),
                    )],
                    title: format!("sign in: {}", agent.name),
                    on_exit: Some(Box::new(move || events.emit(DaemonEvent::AgentsChanged))),
                },
                rows,
                cols,
            )
            .map_err(failed)?;
        Ok(Response::Terminal { terminal })
    }

    /// Run the vendor's own sign-in for an account, in a terminal in the
    /// workspace's dock.
    ///
    /// Ginka performs no login: the browser round-trip and the token are the
    /// vendor's, written into the account's directory. When the command
    /// exits, the next `Accounts` asks the vendor again.
    fn login_account(
        &mut self,
        id: &ginka_protocol::AccountId,
        workspace: &WorkspaceId,
        rows: u16,
        cols: u16,
    ) -> Result<Response, RpcError> {
        let worktree = self.worktree(workspace)?;
        let (driver, env) = self.account_env(id)?;
        let command = driver.login_command().ok_or_else(|| {
            RpcError::failed(format!(
                "{} has no sign-in command; sign in with the CLI itself",
                driver.display_name()
            ))
        })?;
        // The directories and nothing else: a login does not need the
        // account's own variables, and one of those may be a key.
        let env = crate::account::without_own_variables(&self.settings, id, env);
        let label = self
            .settings
            .accounts
            .get(&id.0)
            .map(|account| account.label.clone())
            .unwrap_or_else(|| driver.display_name().to_string());
        let stale = self.accounts_stale.clone();
        let events = self.events.clone();
        let terminal = self
            .terminals
            .open_command(
                workspace,
                &worktree.path,
                crate::terminal::TerminalCommand {
                    program: command.program,
                    args: command.args,
                    env,
                    title: format!("sign in: {label}"),
                    on_exit: Some(Box::new(move || {
                        stale.store(true, std::sync::atomic::Ordering::SeqCst);
                        events.emit(DaemonEvent::AccountsChanged);
                    })),
                },
                rows,
                cols,
            )
            .map_err(failed)?;
        Ok(Response::Terminal { terminal })
    }

    /// Ask the provider for an account's rate-limit windows now, and keep the
    /// answer (`docs/accounts.md` §6).
    fn refresh_plan_usage(
        &mut self,
        account: &ginka_protocol::AccountId,
    ) -> Result<Response, RpcError> {
        let (driver, env) = self.account_env(account)?;
        let Some(usage) = crate::driver::probe::probe_plan_usage(driver.as_ref(), &env) else {
            return Ok(Response::PlanUsage { snapshot: None });
        };
        let snapshot = crate::usage::record_plan(
            &self.conn(),
            account,
            &usage,
            now(),
            ginka_protocol::model::PlanSource::Fetched,
        )
        .map_err(failed)?;
        self.events.emit(DaemonEvent::PlanUsageChanged {
            snapshot: snapshot.clone(),
        });
        Ok(Response::PlanUsage {
            snapshot: Some(snapshot),
        })
    }

    /// Spend one of an account's earned resets, and read its windows again.
    fn spend_reset_credit(
        &mut self,
        account: &ginka_protocol::AccountId,
    ) -> Result<Response, RpcError> {
        let (driver, env) = self.account_env(account)?;
        let attempt = uuid::Uuid::new_v4().to_string();
        if driver.reset_credit_probe(&attempt).is_none() {
            return Err(RpcError::failed(format!(
                "{} has no resets to spend",
                driver.display_name()
            )));
        }
        let outcome = crate::driver::probe::spend_reset_credit(driver.as_ref(), &env, &attempt)
            .ok_or_else(|| {
                RpcError::failed(
                    "the provider did not answer, so a reset may or may not have been spent; \
                     refresh the login to see",
                )
            })?
            .map_err(RpcError::failed)?;
        // The reset stands whether or not the reading after it arrives.
        let snapshot = match self.refresh_plan_usage(account) {
            Ok(Response::PlanUsage { snapshot }) => snapshot,
            _ => None,
        };
        Ok(Response::ResetCredit { outcome, snapshot })
    }

    /// Change what agents are handed, from the settings as the file has them:
    /// it may have been edited since it was last looked at.
    fn change_tools(
        &mut self,
        change: impl FnOnce(&mut crate::tools::ToolSettings) -> Result<(), String>,
    ) -> Result<Response, RpcError> {
        self.reload_settings_if_changed();
        let mut settings = self.settings.clone();
        change(&mut settings.tools).map_err(RpcError::failed)?;
        crate::settings::save(&self.paths.daemon_settings(), &settings).map_err(failed)?;
        self.take_settings(settings);
        Ok(Response::Ack)
    }

    /// Write the settings back, so a change made through a request survives
    /// the daemon.
    fn save_settings(&self) -> Result<(), RpcError> {
        crate::settings::save(&self.paths.daemon_settings(), &self.settings).map_err(failed)
    }

    /// Start an agent in a workspace.
    #[allow(clippy::too_many_arguments)]
    fn start_session(
        &mut self,
        workspace: WorkspaceId,
        agent: &str,
        prompt: String,
        model: Option<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
        account: Option<ginka_protocol::AccountId>,
        access_mode: AccessMode,
        origin: Option<SessionOrigin>,
    ) -> Result<Response, RpcError> {
        use crate::conversation_commands::{self as conversation, Command};
        self.wake_workspace(&workspace);
        // `/plan` on a new conversation: the conversation keeps the mode it
        // was asked for, and only this first turn runs read-only.
        let mut first_turn = None;
        let mut prompt = prompt;
        let worktree = self.worktree(&workspace)?.path;
        let mut instruction = None;
        let goal = match self.own_command(&worktree, &prompt) {
            Some(Command::Plan(request)) => {
                if request.is_empty() {
                    return Err(RpcError::failed("/plan needs something to plan"));
                }
                prompt = request.to_owned();
                first_turn = Some(AccessMode::ReadOnly);
                instruction = Some(conversation::PLAN_INSTRUCTION.to_string());
                None
            }
            Some(Command::Review(_)) => {
                first_turn = Some(AccessMode::ReadOnly);
                instruction = Some(conversation::REVIEW_INSTRUCTION.to_string());
                None
            }
            Some(Command::Init(_)) => {
                instruction = Some(conversation::INIT_INSTRUCTION.to_string());
                None
            }
            Some(Command::Compact) => {
                return Err(RpcError::failed("/compact needs an existing conversation"));
            }
            Some(Command::Goal(objective)) if !objective.is_empty() => Some(objective.to_owned()),
            Some(Command::Side(_) | Command::Btw(_)) => {
                return Err(RpcError::failed(
                    "/side and /btw need an existing conversation",
                ));
            }
            Some(Command::Fork(_)) => {
                return Err(RpcError::failed("/fork needs an existing conversation"));
            }
            Some(Command::Clear(_)) => {
                return Err(RpcError::failed("/clear needs an existing conversation"));
            }
            Some(Command::ClearGoal | Command::PauseGoal | Command::ResumeGoal) => {
                return Err(RpcError::failed(
                    "/goal done, pause and resume need an existing goal",
                ));
            }
            Some(Command::Goal(_)) => return Err(RpcError::failed("/goal needs an objective")),
            None => {
                instruction = self.command_file_instruction(&worktree, agent, &prompt);
                None
            }
        };
        let prompt = goal.clone().unwrap_or(prompt);
        let preamble = match &goal {
            Some(objective) => Some(conversation::goal_preamble(objective)),
            None => instruction,
        };
        self.start_session_with_context(
            workspace,
            agent,
            prompt,
            model,
            reasoning_effort,
            service_tier,
            account,
            access_mode,
            origin,
            preamble,
            goal,
            first_turn,
            None,
        )
    }

    /// Start a fresh vendor thread with optional context kept outside its transcript.
    #[allow(clippy::too_many_arguments)]
    fn start_session_with_context(
        &mut self,
        workspace: WorkspaceId,
        agent: &str,
        prompt: String,
        model: Option<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
        account: Option<ginka_protocol::AccountId>,
        access_mode: AccessMode,
        origin: Option<SessionOrigin>,
        preamble: Option<String>,
        goal: Option<String>,
        first_turn: Option<AccessMode>,
        side_of: Option<SideOf>,
    ) -> Result<Response, RpcError> {
        let worktree = self.worktree(&workspace)?;
        let driver = self.driver(agent)?;
        let account = crate::account::resolve(&self.settings, driver.id(), account.as_ref())
            .map_err(account_error)?;
        if let Some(origin) = &origin
            && let Some(existing) = session::find_by_origin(&self.conn(), origin).map_err(failed)?
        {
            return Err(RpcError::failed(format!(
                "session {} is already answering that thread; send to it, or close its origin first",
                existing.id
            )));
        }
        let now = now();
        let session = Session {
            id: SessionId(uuid::Uuid::new_v4().simple().to_string()),
            workspace,
            agent: driver.id().to_string(),
            account: account.clone(),
            model: model.clone(),
            reasoning_effort: reasoning_effort.clone(),
            service_tier: service_tier.clone(),
            state: SessionState::Starting,
            // What this conversation is about, taken from what was asked. The
            // user can rename it; nothing else writes it, because the agent's
            // own summary is a different thing and changes every turn.
            title: Some(title_from(&prompt)),
            summary: None,
            vendor_session_id: None,
            access_mode,
            origin,
            side_of,
            created_at: now,
            updated_at: now,
        };
        session::insert(&self.conn(), &session).map_err(failed)?;
        if let Some(objective) = goal {
            self.start_goal(&session.id, &objective)?;
        }
        self.events.emit(DaemonEvent::SessionStarted {
            session: Box::new(session.clone()),
        });

        // The agent reads files, not URIs: an attachment the user mentioned
        // reaches it as a path on this host (§3.3 N6). The transcript keeps
        // the reference, so the window can still draw the attachment.
        // A narrower first turn (`/plan`) never widens what was asked.
        let narrower = first_turn.filter(|mode| mode.is_narrower_than(access_mode));
        let mut spec = SessionSpec::new(&worktree.path, self.expand_attachments(&prompt))
            .with_attachments(self.paths.attachments())
            .with_preamble(preamble)
            .with_skills(self.skill_calls(&worktree, &session))
            .with_model_added(self.is_added_model(agent, model.as_deref()))
            .with_model(model)
            .with_reasoning_effort(reasoning_effort)
            .with_service_tier(service_tier)
            .with_access_mode(narrower.unwrap_or(access_mode))
            .with_narrowed(narrower.is_some())
            .with_folders(self.folders_of(&worktree)?)
            .with_mcp_servers(self.mcp_servers(&worktree.path, &session.id));
        for (key, value) in self.account_layer(driver.as_ref(), &account)? {
            spec = spec.with_env(key, value);
        }
        self.sessions
            .start(session.id.clone(), driver, spec)
            .map_err(failed)?;
        Ok(Response::Session { session })
    }

    /// Run a conversation's later turns under another access mode.
    ///
    /// Every turn is a process launched with its mode, so the vendor's thread
    /// is kept: the next process is simply started with the new one.
    fn set_session_access(
        &mut self,
        id: &SessionId,
        access_mode: AccessMode,
    ) -> Result<Response, RpcError> {
        let mut stored = self.session(id)?;
        if stored.access_mode == access_mode {
            return Ok(Response::Session { session: stored });
        }
        // Whoever can write in the channel drives this agent, so its mode is
        // the binding's (`docs/connectors.md`) for as long as it lives.
        if stored.origin.is_some() {
            return Err(RpcError::failed(format!(
                "session {id} came from a chat platform, whose channel sets its access mode"
            )));
        }
        let updated_at = now();
        if !session::update_access_mode(&self.conn(), id, access_mode, updated_at)
            .map_err(failed)?
        {
            return Err(RpcError::not_found(format!("session {id}")));
        }
        stored.access_mode = access_mode;
        stored.updated_at = updated_at;
        self.events.emit(DaemonEvent::SessionOptionsChanged {
            session: Box::new(stored.clone()),
        });
        Ok(Response::Session { session: stored })
    }

    /// Apply provider options to later turns without losing the vendor thread
    /// when its transport can carry them on resume.
    fn update_session_options(
        &mut self,
        id: &SessionId,
        model: Option<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
    ) -> Result<Response, RpcError> {
        let mut stored = self.session(id)?;
        let before = SessionOptions {
            model: stored.model.clone(),
            reasoning_effort: stored.reasoning_effort.clone(),
            service_tier: stored.service_tier.clone(),
            access_mode: stored.access_mode,
            account: Some(stored.account.clone()),
        };
        let after = SessionOptions {
            model: model.clone(),
            reasoning_effort: reasoning_effort.clone(),
            service_tier: service_tier.clone(),
            ..before.clone()
        };
        if before == after {
            return Ok(Response::SessionOptionsApplied {
                session: stored,
                outcome: OptionOutcome::Absorbed,
            });
        }

        let driver = self.driver(&stored.agent)?;
        let outcome = if SessionOptions::forces_restart(&before, &after) {
            OptionOutcome::RestartRequired
        } else {
            driver.apply_options(&before, &after)
        };
        if outcome.absorbed() {
            let updated_at = now();
            let changed = session::update_provider_options(
                &self.conn(),
                id,
                model.as_deref(),
                reasoning_effort.as_deref(),
                service_tier.as_deref(),
                updated_at,
            )
            .map_err(failed)?;
            if !changed {
                return Err(RpcError::not_found(format!("session {id}")));
            }
            stored.model = model;
            stored.reasoning_effort = reasoning_effort;
            stored.service_tier = service_tier;
            stored.updated_at = updated_at;
            self.events.emit(DaemonEvent::SessionOptionsChanged {
                session: Box::new(stored.clone()),
            });
        } else {
            stored =
                self.replace_session_for_options(&stored, model, reasoning_effort, service_tier)?;
        }
        Ok(Response::SessionOptionsApplied {
            session: stored,
            outcome,
        })
    }

    /// Replace a provider thread that cannot absorb an option change.
    ///
    /// The normalized transcript is copied and summarized into a one-shot
    /// handoff, so the first turn of the replacement starts a fresh vendor
    /// thread without losing what the conversation was about.
    fn replace_session_for_options(
        &mut self,
        original: &Session,
        model: Option<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
    ) -> Result<Session, RpcError> {
        let created_at = now().max(original.created_at.saturating_add(1));
        let replacement = Session {
            id: SessionId(uuid::Uuid::new_v4().simple().to_string()),
            workspace: original.workspace.clone(),
            agent: original.agent.clone(),
            account: original.account.clone(),
            model,
            reasoning_effort,
            service_tier,
            state: SessionState::Idle,
            title: original.title.clone(),
            summary: None,
            vendor_session_id: None,
            access_mode: original.access_mode,
            origin: original.origin.clone(),
            side_of: original.side_of.clone(),
            created_at,
            updated_at: created_at,
        };
        {
            let mut conn = self.conn();
            let tx = conn.transaction().map_err(failed)?;
            if original.origin.is_some() {
                session::close_origin(&tx, &original.id).map_err(failed)?;
            }
            session::insert(&tx, &replacement).map_err(failed)?;
            if let Some(objective) =
                crate::conversation_commands::goal(&tx, &original.id).map_err(failed)?
            {
                crate::conversation_commands::set_goal(&tx, &replacement.id, Some(&objective))
                    .map_err(failed)?;
            }
            crate::conversation_commands::move_sides(&tx, &original.id, &replacement.id)
                .map_err(failed)?;
            session::copy_transcript(&tx, &original.id, &replacement.id, None).map_err(failed)?;
            session::copy_subdirectory(&tx, &original.id, &replacement.id).map_err(failed)?;
            let carried = session::transcript(&tx, &replacement.id, None, None).map_err(failed)?;
            let digest =
                crate::handoff::digest(&carried, &original.agent, crate::handoff::DEFAULT_BUDGET);
            if !digest.is_empty() {
                session::set_handoff(&tx, &replacement.id, &digest).map_err(failed)?;
            }
            tx.commit().map_err(failed)?;
        }
        if self.sessions.is_running(&original.id) {
            self.sessions.cancel(&original.id);
        }
        self.events.emit(DaemonEvent::SessionStarted {
            session: Box::new(replacement.clone()),
        });
        Ok(replacement)
    }

    /// Copy a conversation up to a point, to carry on from there.
    ///
    /// On the same agent, and a login that sees the same conversations, the
    /// copy inherits the vendor's thread and continuing it continues the same
    /// conversation. Onto another agent or an isolated login it cannot — the
    /// thread lives in the other vendor's store, or in the other account's
    /// directory — so the copy is handed a digest of
    /// the record instead, on its first turn (`crate::handoff`). The record
    /// is the daemon's own, in one shape whatever wrote it, which is what
    /// makes the move possible at all.
    fn fork_session(
        &mut self,
        id: &SessionId,
        after: Option<u64>,
        agent: Option<&str>,
        model: Option<String>,
        account: Option<ginka_protocol::AccountId>,
        fresh_thread: bool,
    ) -> Result<Response, RpcError> {
        let original = self.session(id)?;
        let driver = self.driver(agent.unwrap_or(&original.agent))?;
        let same_agent = driver.id() == original.agent;
        let account = match account {
            Some(account) => crate::account::resolve(&self.settings, driver.id(), Some(&account))
                .map_err(account_error)?,
            // No login named: the original's where the agent is the same,
            // the provider's active account where it is not — the original's
            // login belongs to another provider.
            None if same_agent => original.account.clone(),
            None => {
                crate::account::resolve(&self.settings, driver.id(), None).map_err(account_error)?
            }
        };
        // A fresh thread is a move in all but name: the vendor's thread holds
        // what is being replaced, so the digest stands in for it.
        let moved = !same_agent
            || !self.shares_threads(driver.as_ref(), &account, &original.account)
            || fresh_thread;
        // The vendor's thread remembers everything said in it, so a fork from
        // an earlier point cannot keep it; nor can one on an agent that
        // cannot branch a thread, or the two would write into one. Those
        // start a thread of their own and are handed the record.
        let last = session::transcript(&self.conn(), id, None, None)
            .map_err(failed)?
            .last()
            .map(|entry| entry.seq);
        let truncated = after.is_some_and(|after| last.is_some_and(|last| after < last));
        let own_thread = moved || truncated || !driver.branches_threads();
        let keeps_model_options = same_agent
            && model
                .as_ref()
                .is_none_or(|model| original.model.as_ref() == Some(model));

        let now = now();
        let fork = Session {
            id: SessionId(uuid::Uuid::new_v4().simple().to_string()),
            workspace: original.workspace.clone(),
            agent: driver.id().to_string(),
            account,
            model: match model {
                Some(model) => Some(model),
                // A model id is the vendor's; it does not carry across.
                None if same_agent => original.model.clone(),
                None => None,
            },
            reasoning_effort: keeps_model_options
                .then_some(original.reasoning_effort.clone())
                .flatten(),
            service_tier: keeps_model_options
                .then_some(original.service_tier.clone())
                .flatten(),
            // What the agent may touch is a property of the conversation,
            // and the fork is the same conversation. Where it came from is
            // not: the thread that started the original keeps talking to
            // the original.
            access_mode: original.access_mode,
            origin: None,
            // An edited prompt is the same aside taken another way; a fork is
            // a conversation of its own.
            side_of: original.side_of.clone().filter(|_| fresh_thread),
            // A fork has not run anything yet.
            state: SessionState::Idle,
            title: Some(match (&original.title, moved) {
                // An edited prompt is the same conversation taken another way.
                (Some(title), _) if fresh_thread => title.clone(),
                (None, _) if fresh_thread => "edited".to_string(),
                (Some(title), false) => format!("{title} (fork)"),
                (Some(title), true) => format!("{title} ({} fork)", driver.id()),
                (None, false) => "fork".to_string(),
                (None, true) => format!("{} fork", driver.id()),
            }),
            summary: (moved && !fresh_thread).then(|| format!("moved from {}", original.agent)),
            // Inherited only where continuing it would continue the same
            // conversation; elsewhere the digest stands in for it.
            vendor_session_id: (!own_thread)
                .then_some(original.vendor_session_id.clone())
                .flatten(),
            created_at: now,
            updated_at: now,
        };
        {
            let conn = self.conn();
            session::insert(&conn, &fork).map_err(failed)?;
            session::copy_transcript(&conn, id, &fork.id, after).map_err(failed)?;
            session::copy_subdirectory(&conn, id, &fork.id).map_err(failed)?;
            if fork.vendor_session_id.is_some() {
                // Shares the original's thread until its first turn branches it.
                session::set_fork_thread(&conn, &fork.id, true).map_err(failed)?;
            }
            if let Some(objective) =
                crate::conversation_commands::goal(&conn, id).map_err(failed)?
            {
                crate::conversation_commands::set_goal(&conn, &fork.id, Some(&objective))
                    .map_err(failed)?;
            }
            if own_thread {
                let carried = session::transcript(&conn, &fork.id, None, None).map_err(failed)?;
                let digest = crate::handoff::digest(
                    &carried,
                    &original.agent,
                    crate::handoff::DEFAULT_BUDGET,
                );
                if !digest.is_empty() {
                    session::set_handoff(&conn, &fork.id, &digest).map_err(failed)?;
                }
            }
        }
        self.events.emit(DaemonEvent::SessionStarted {
            session: Box::new(fork.clone()),
        });
        Ok(Response::Session { session: fork })
    }

    /// Where the CLIs keep their conversations for this service.
    fn cli_roots(&self) -> crate::cli_sessions::Roots {
        self.cli_roots
            .clone()
            .unwrap_or_else(crate::cli_sessions::Roots::from_env)
    }

    /// The conversations the CLIs keep for a workspace's directory that no
    /// session holds, newest first.
    fn cli_sessions(
        &mut self,
        workspace: &WorkspaceId,
        limit: usize,
    ) -> Result<Vec<crate::cli_sessions::Found>, RpcError> {
        let worktree = self.worktree(workspace)?;
        let known = session::vendor_ids(&self.conn()).map_err(failed)?;
        let stores = self.cli_stores();
        Ok(crate::cli_sessions::list(
            &mut self.cli_index,
            &stores,
            &worktree.path,
            &known,
            limit,
        ))
    }

    /// Where on this host the CLIs have been run, and for which of it there
    /// is a project already.
    fn cli_directories(&mut self) -> Result<Response, RpcError> {
        let known = session::vendor_ids(&self.conn()).map_err(failed)?;
        let stores = self.cli_stores();
        let mut owners = std::collections::HashMap::new();
        for project in self.projects()? {
            for worktree in project::list_worktrees(&self.conn(), &project.name).map_err(failed)? {
                owners.insert(worktree.path, project.name.clone());
            }
        }
        let mut directories = crate::cli_sessions::directories(
            &mut self.cli_index,
            &stores,
            &known,
            &owners.keys().cloned().collect(),
        );
        for directory in &mut directories {
            directory.project = owners.get(&directory.path).cloned();
        }
        Ok(Response::CliDirectories { directories })
    }

    /// Make a session of a conversation an agent's CLI started here.
    fn adopt_cli_session(
        &mut self,
        workspace: &WorkspaceId,
        agent: &str,
        vendor_id: &str,
    ) -> Result<Response, RpcError> {
        let worktree = self.worktree(workspace)?;
        self.driver(agent)?;
        if session::vendor_ids(&self.conn())
            .map_err(failed)?
            .contains(vendor_id)
        {
            return Err(RpcError::failed(format!(
                "a session already holds {agent} conversation {vendor_id}"
            )));
        }
        let stores = self.cli_stores();
        let found = crate::cli_sessions::find(
            &mut self.cli_index,
            &stores,
            &worktree.path,
            agent,
            vendor_id,
        )
        .ok_or_else(|| {
            RpcError::not_found(format!(
                "no {agent} conversation {vendor_id} was started in {}",
                worktree.path.display()
            ))
        })?;
        let adopted = self.hold(workspace, &found, now())?;
        self.events.emit(DaemonEvent::SessionStarted {
            session: Box::new(adopted.clone()),
        });
        if let Some((project, _)) = workspace.parts() {
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
        Ok(Response::Session { session: adopted })
    }

    /// Bring in every conversation the CLIs keep for a project's workspaces.
    ///
    /// Each keeps the time it was last written to, so a hundred old threads
    /// do not push what the user is working on off the top of the list.
    fn import_cli_sessions(
        &mut self,
        name: &ProjectName,
        days: Option<u32>,
    ) -> Result<Response, RpcError> {
        self.project(name)?;
        let since = match days.unwrap_or(30) {
            0 => 0,
            days => now() - i64::from(days) * 24 * 60 * 60,
        };
        let mut worktrees = project::list_worktrees(&self.conn(), name).map_err(failed)?;
        worktrees.retain(|worktree| worktree.cleaned_at.is_none());
        let mut found = Vec::new();
        for worktree in worktrees {
            let workspace = worktree.workspace_id();
            found.extend(
                self.cli_sessions(&workspace, crate::cli_sessions::IMPORT_LIMIT)?
                    .into_iter()
                    .filter(|found| found.session.updated_at >= since)
                    .filter(|found| self.drivers.get(&found.session.agent).is_some())
                    .map(|found| (workspace.clone(), found)),
            );
        }
        found.sort_by_key(|(_, found)| std::cmp::Reverse(found.session.updated_at));
        found.truncate(crate::cli_sessions::IMPORT_LIMIT);
        let mut sessions = Vec::new();
        let mut unread = 0;
        for (workspace, found) in found {
            match self.hold(&workspace, &found, found.session.updated_at) {
                Ok(session) => sessions.push(session),
                Err(error) => {
                    tracing::warn!(%error, id = %found.session.vendor_session_id,
                        "could not import a conversation");
                    unread += 1;
                }
            }
        }
        // One announcement: each of these is old news, not something started.
        self.events.emit(DaemonEvent::WorkspacesChanged {
            project: name.clone(),
        });
        Ok(Response::CliImported {
            sessions,
            failed: unread,
        })
    }

    /// Store a session that holds a conversation found on disk.
    fn hold(
        &self,
        workspace: &WorkspaceId,
        found: &crate::cli_sessions::Found,
        at: i64,
    ) -> Result<Session, RpcError> {
        let imported = crate::cli_sessions::transcript(found).map_err(failed)?;
        let held = Session {
            id: SessionId(uuid::Uuid::new_v4().simple().to_string()),
            workspace: workspace.clone(),
            agent: found.session.agent.clone(),
            account: found.session.account.clone(),
            // Carried on with the model it was having the conversation with.
            model: found.session.model.clone(),
            reasoning_effort: None,
            service_tier: None,
            access_mode: AccessMode::default(),
            origin: None,
            side_of: None,
            state: SessionState::Idle,
            title: Some(found.session.title.clone()).filter(|title| !title.is_empty()),
            summary: Some(format!("resumed from the {} CLI", found.session.agent)),
            vendor_session_id: Some(found.session.vendor_session_id.clone()),
            created_at: at,
            updated_at: at,
        };
        let mut conn = self.conn();
        let tx = conn.transaction().map_err(failed)?;
        session::insert(&tx, &held).map_err(failed)?;
        if let Some(below) = &found.session.subdirectory {
            session::set_subdirectory(&tx, &held.id, below).map_err(failed)?;
        }
        for (said, payload) in &imported {
            // An entry the vendor did not date is placed with the session.
            let said = if *said > 0 { *said } else { at };
            session::append(&tx, &held.id, payload, said).map_err(failed)?;
        }
        session::touch(&tx, &held.id, at).map_err(failed)?;
        tx.commit().map_err(failed)?;
        Ok(held)
    }

    /// Put in the transcript what the vendor's own CLI has added to a
    /// session's thread since the transcript was last written to. Answers how
    /// many entries that was.
    ///
    /// The caller has made sure the agent is not working: its own turn is in
    /// the same file.
    fn catch_up(&self, stored: &Session) -> Result<u32, RpcError> {
        let Some(vendor_id) = &stored.vendor_session_id else {
            return Ok(0);
        };
        let (last, turns) = {
            let conn = self.conn();
            // A fork that has not taken its first turn still names the
            // original's thread, where someone else is being talked to.
            if session::fork_thread(&conn, &stored.id).map_err(failed)? {
                return Ok(0);
            }
            let Some(last) = session::last_entry_at(&conn, &stored.id).map_err(failed)? else {
                return Ok(0);
            };
            let turns = session::turns_completed(&conn, &stored.id).map_err(failed)?;
            (last, turns)
        };
        let driver = self.driver(&stored.agent)?;
        if driver.shared_state().is_none() {
            return Ok(0);
        }
        let Some(path) = self
            .account_home(driver.as_ref(), &stored.account)
            .and_then(|home| crate::cli_sessions::locate(&stored.agent, &home, vendor_id))
        else {
            return Ok(0);
        };
        let said =
            crate::cli_sessions::since(&stored.agent, &path, last, turns + 1).map_err(failed)?;
        for (at, payload) in &said {
            let seq = session::append(&self.conn(), &stored.id, payload, *at).map_err(failed)?;
            self.events.emit(DaemonEvent::SessionEvent {
                session: stored.id.clone(),
                entry: ginka_protocol::model::TranscriptEntry {
                    seq,
                    at: *at,
                    payload: payload.clone(),
                },
            });
        }
        Ok(u32::try_from(said.len()).unwrap_or(u32::MAX))
    }

    /// Where a session's agent runs: the directory its conversation was begun
    /// in, or the top of the worktree — also when that directory is not in
    /// what is checked out, since either CLI finds the thread by its id.
    fn session_dir(
        &self,
        id: &SessionId,
        worktree: &std::path::Path,
    ) -> Result<std::path::PathBuf, RpcError> {
        Ok(session::subdirectory(&self.conn(), id)
            .map_err(failed)?
            .map(|below| worktree.join(below))
            .filter(|place| place.is_dir())
            .unwrap_or_else(|| worktree.to_path_buf()))
    }

    /// The other folders an agent in `worktree` is let into: the workspace's
    /// own worktree of each, or the folder itself. One that is gone, or on a
    /// disk that is not mounted, is left out rather than failing the turn.
    fn folders_of(&self, worktree: &Worktree) -> Result<Vec<std::path::PathBuf>, RpcError> {
        let project = self.project(&worktree.project)?;
        let mut folders =
            repositories::folders(&self.conn(), &project, worktree).map_err(failed)?;
        folders.retain(|folder| {
            let there = folder.is_dir();
            if !there {
                tracing::warn!(folder = %folder.display(), "a project's folder is not there");
            }
            there
        });
        Ok(folders)
    }

    /// What a person would type to carry a session on in the vendor's CLI.
    fn resume_command(
        &self,
        id: &SessionId,
    ) -> Result<ginka_protocol::model::ResumeCommand, RpcError> {
        let stored = self.session(id)?;
        let worktree = self.worktree(&stored.workspace)?;
        let driver = self.driver(&stored.agent)?;
        let unstarted = session::fork_thread(&self.conn(), id).map_err(failed)?;
        let vendor_id = stored
            .vendor_session_id
            .as_deref()
            .filter(|_| !unstarted)
            .ok_or_else(|| {
                RpcError::failed(
                    "the conversation has no thread of its own yet; send a message first",
                )
            })?;
        let command = driver.interactive_resume(vendor_id).ok_or_else(|| {
            RpcError::failed(format!(
                "{} cannot pick up a conversation in its own CLI",
                driver.display_name()
            ))
        })?;
        let layer = self.account_layer(driver.as_ref(), &stored.account)?;
        let mut env = crate::account::without_own_variables(&self.settings, &stored.account, layer);
        // The default login's directory is only worth saying when Ginka was
        // told to use another than the vendor's.
        if stored.account.is_default()
            && let Some(variable) = driver.home_variable()
            && let Some(home) = self
                .settings
                .agents
                .get(driver.id())
                .and_then(|agent| agent.env.get(variable))
        {
            env.push((variable.to_string(), home.clone()));
        }
        Ok(ginka_protocol::model::ResumeCommand {
            program: command.program,
            args: command.args,
            cwd: self.session_dir(id, &worktree.path)?,
            env,
        })
    }

    /// Refuse while the vendor's own CLI has the session's thread open in one
    /// of our terminals: two processes writing one thread is two conversations.
    fn refuse_while_in_cli(&self, id: &SessionId) -> Result<(), RpcError> {
        let open = self
            .in_cli
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(id);
        if open {
            return Err(RpcError::failed(
                "the session is open in the agent's own CLI, in a terminal; close that to go on here",
            ));
        }
        Ok(())
    }

    /// Carry a session on in the vendor's own CLI, in the workspace's dock.
    fn open_in_cli(&mut self, id: &SessionId, rows: u16, cols: u16) -> Result<Response, RpcError> {
        let stored = self.session(id)?;
        if self.sessions.is_running(id) {
            return Err(RpcError::failed(
                "the session is still working; two agents cannot write to one thread",
            ));
        }
        self.refuse_while_in_cli(id)?;
        let command = self.resume_command(id)?;
        // Here the process is Ginka's to start, so it gets everything a turn
        // would: the provider's variables and the account's own.
        let driver = self.driver(&stored.agent)?;
        let mut env: Vec<(String, String)> = self
            .settings
            .agents
            .get(driver.id())
            .map(|agent| {
                agent
                    .env
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default();
        env.extend(self.account_layer(driver.as_ref(), &stored.account)?);
        let events = self.events.clone();
        let left = id.clone();
        let title = stored
            .title
            .clone()
            .unwrap_or_else(|| driver.display_name().to_string());
        let in_cli = self.in_cli.clone();
        let lock = |set: &Mutex<std::collections::HashSet<SessionId>>, open: bool| {
            let mut set = set
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if open {
                set.insert(id.clone());
            } else {
                set.remove(id);
            }
        };
        // Before it starts, because it may be gone before the next line runs.
        lock(&self.in_cli, true);
        let terminal = self
            .terminals
            .open_command(
                &stored.workspace,
                &command.cwd,
                crate::terminal::TerminalCommand {
                    program: command.program,
                    args: command.args,
                    env,
                    title: format!("{}: {title}", driver.id()),
                    on_exit: Some(Box::new(move || {
                        in_cli
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&left);
                        events.emit(DaemonEvent::CliSessionClosed { session: left });
                    })),
                },
                rows,
                cols,
            )
            .inspect_err(|_| lock(&self.in_cli, false))
            .map_err(failed)?;
        Ok(Response::Terminal { terminal })
    }

    /// Carry a conversation on, in place, on another login or agent.
    ///
    /// Only ever at someone's request (`docs/accounts.md` §7): a login that
    /// has run out does not hand its work to the next one by itself.
    fn switch_session(
        &mut self,
        id: &SessionId,
        account: Option<ginka_protocol::AccountId>,
        agent: Option<&str>,
        model: Option<String>,
    ) -> Result<Response, RpcError> {
        let original = self.session(id)?;
        if self.sessions.is_running(id) {
            return Err(RpcError::failed(
                "the session is still working; switch it once the turn ends",
            ));
        }
        self.refuse_while_in_cli(id)?;
        let agent = match (agent, &account) {
            (Some(agent), _) => agent.to_string(),
            (None, Some(account)) => {
                crate::account::provider_of(&self.settings, account).map_err(account_error)?
            }
            (None, None) => original.agent.clone(),
        };
        let driver = self.driver(&agent)?;
        let same_agent = driver.id() == original.agent;
        let account = match account {
            None if same_agent => original.account.clone(),
            account => crate::account::resolve(&self.settings, driver.id(), account.as_ref())
                .map_err(account_error)?,
        };
        let new_model = model.is_some() && model != original.model;
        let mut switched = Session {
            agent: driver.id().to_string(),
            account,
            model: match model {
                Some(model) => Some(model),
                // A model id is the vendor's; it does not carry across.
                None if same_agent => original.model.clone(),
                None => None,
            },
            updated_at: now(),
            ..original.clone()
        };
        if !same_agent || new_model {
            switched.reasoning_effort = None;
            switched.service_tier = None;
        }
        let options = |session: &Session| SessionOptions {
            model: session.model.clone(),
            reasoning_effort: session.reasoning_effort.clone(),
            service_tier: session.service_tier.clone(),
            access_mode: session.access_mode,
            account: None,
        };
        let (before, after) = (options(&original), options(&switched));
        let keeps_thread = same_agent
            && self.shares_threads(driver.as_ref(), &switched.account, &original.account)
            && (before == after || driver.apply_options(&before, &after).absorbed());
        // What was said to the old thread elsewhere belongs in the digest.
        if !keeps_thread && let Err(error) = self.catch_up(&original) {
            tracing::warn!(%error, session = %id, "could not read what the CLI added");
        }
        {
            let mut conn = self.conn();
            let tx = conn.transaction().map_err(failed)?;
            if !session::switch(&tx, &switched).map_err(failed)? {
                return Err(RpcError::not_found(format!("session {id}")));
            }
            // Without a thread there is nothing to lose, and the digest it
            // may already be owed still stands.
            if !keeps_thread && original.vendor_session_id.is_some() {
                let entries = session::transcript(&tx, id, None, None).map_err(failed)?;
                let digest = crate::handoff::digest(
                    &entries,
                    &original.agent,
                    crate::handoff::DEFAULT_BUDGET,
                );
                session::drop_vendor_thread(&tx, id).map_err(failed)?;
                if !digest.is_empty() {
                    session::set_handoff(&tx, id, &digest).map_err(failed)?;
                }
                switched.vendor_session_id = None;
            }
            tx.commit().map_err(failed)?;
        }
        self.events.emit(DaemonEvent::SessionOptionsChanged {
            session: Box::new(switched.clone()),
        });
        // The limit that was holding the queue was the other login's.
        if switched.account != original.account
            && self.sessions.queue_resume_at(id).is_some()
            && self.sessions.set_queue_paused(id, false)
        {
            self.dispatch_front(id)?;
        }
        Ok(Response::Session {
            session: self.session(id)?,
        })
    }

    /// Carry a conversation on, in place, in another workspace.
    fn move_session(
        &mut self,
        id: &SessionId,
        workspace: &WorkspaceId,
    ) -> Result<Response, RpcError> {
        let original = self.session(id)?;
        if original.workspace == *workspace {
            return Ok(Response::Session { session: original });
        }
        if self.sessions.is_running(id) {
            return Err(RpcError::failed(
                "the session is still working; move it once the turn ends",
            ));
        }
        self.refuse_while_in_cli(id)?;
        // Whoever writes in the thread was let into that workspace, not into
        // whichever this is.
        if original.origin.is_some() {
            return Err(RpcError::failed(
                "the session is answering a chat thread; fork it, or close its origin first",
            ));
        }
        let target = self.worktree(workspace)?;
        if target.archived {
            return Err(RpcError::failed(format!(
                "{workspace} is archived; restore it first"
            )));
        }
        // Where the work was done, even when that folder is gone by now.
        let from = project::find_worktree(&self.conn(), &original.workspace)
            .map_err(failed)?
            .map(|worktree| worktree.path)
            .unwrap_or_else(|| original.workspace.0.clone().into());
        if let Err(error) = self.catch_up(&original) {
            tracing::warn!(%error, session = %id, "could not read what the CLI added");
        }
        {
            let mut conn = self.conn();
            let tx = conn.transaction().map_err(failed)?;
            session::relocate(&tx, id, workspace, now()).map_err(failed)?;
            // One whose context was cleared has nothing to be told.
            let remembers = original.vendor_session_id.is_some()
                || session::handoff(&tx, id).map_err(failed)?.is_some();
            if remembers {
                let digest = crate::handoff::relocated(
                    &session::transcript(&tx, id, None, None).map_err(failed)?,
                    &original.agent,
                    &from,
                    crate::handoff::DEFAULT_BUDGET,
                );
                session::drop_vendor_thread(&tx, id).map_err(failed)?;
                session::set_handoff(&tx, id, &digest).map_err(failed)?;
            }
            tx.commit().map_err(failed)?;
        }
        // The pull request is of the branch left behind.
        self.end_watches_of(id);
        self.sessions.arrived(
            id,
            &target.path,
            &format!("before: moved from {}", original.workspace),
        );
        let moved = self.session(id)?;
        self.events.emit(DaemonEvent::SessionOptionsChanged {
            session: Box::new(moved.clone()),
        });
        Ok(Response::Session { session: moved })
    }

    /// Edit a sent prompt and run the conversation again from it.
    fn edit_prompt(
        &mut self,
        id: &SessionId,
        seq: u64,
        text: String,
    ) -> Result<Response, RpcError> {
        if text.trim().is_empty() {
            return Err(RpcError::failed("an edited prompt cannot be blank"));
        }
        let original = self.session(id)?;
        if self.sessions.is_running(id) {
            return Err(RpcError::failed(
                "the session is still working; stop it before editing a prompt",
            ));
        }
        let entries = session::transcript(&self.conn(), id, None, None).map_err(failed)?;
        let Some(prompt) = entries.iter().find(|entry| entry.seq == seq) else {
            return Err(RpcError::not_found(format!("no transcript entry {seq}")));
        };
        if !matches!(prompt.payload, TranscriptPayload::User { .. }) {
            return Err(RpcError::failed(format!("entry {seq} is not a prompt")));
        }
        // The turns finished before this prompt: the checkpoint at the end of
        // the last of them (or turn 0, taken before the first) is the state
        // the prompt was sent into.
        let finished = entries
            .iter()
            .filter(|entry| entry.seq < seq)
            .filter(|entry| {
                matches!(
                    entry.payload,
                    TranscriptPayload::Agent {
                        event: AgentEvent::TurnEnd { .. }
                    }
                )
            })
            .count() as u32;
        let before = checkpoint::list(&self.conn(), &original.workspace)
            .map_err(failed)?
            .into_iter()
            .filter(|checkpoint| &checkpoint.session == id && checkpoint.turn == finished)
            // The one the turn took, not a later "before restoring" snapshot.
            .min_by_key(|checkpoint| checkpoint.created_at);
        if let Some(checkpoint) = before {
            self.handle(Request::RestoreCheckpoint {
                checkpoint: checkpoint.id,
            })?;
        }
        let fork =
            match self.fork_session(id, Some(seq.saturating_sub(1)), None, None, None, true)? {
                Response::Session { session } => session,
                other => {
                    return Err(RpcError::failed(format!(
                        "unexpected fork answer: {other:?}"
                    )));
                }
            };
        self.send_message(&fork.id, text)?;
        Ok(Response::Session { session: fork })
    }

    /// Every command a workspace offers, with those the agent of `session`
    /// (the workspace's own, when none is named) has for itself.
    fn slash_commands(
        &self,
        workspace: &WorkspaceId,
        session: Option<&SessionId>,
    ) -> Result<Vec<ginka_protocol::model::SlashCommand>, RpcError> {
        let worktree = self.worktree(workspace)?;
        // The user's own commands live in their home, which is theirs rather
        // than Ginka's `GINKA_HOME`.
        let mut found = crate::commands::discover(&worktree.path, dirs::home_dir().as_deref());
        let session = match session {
            Some(id) => Some(self.session(id)?),
            None => session::latest_for_workspace(&self.conn(), workspace).map_err(failed)?,
        };
        let mut compacts = false;
        if let Some(session) = session {
            let reported = session::reported_commands(&self.conn(), &session.id).map_err(failed)?;
            compacts = reported.iter().any(|name| name == "compact")
                || self.driver(&session.agent).is_ok_and(|driver| {
                    driver
                        .compaction(&SessionSpec::new(&worktree.path, ""), "thread")
                        .is_some()
                });
            found = crate::commands::with_reported(found, &reported);
        }
        // Not offered where nothing would run it.
        found.retain(|command| compacts || command.name != "compact");
        Ok(found)
    }

    /// The command of Ginka's that `text` runs in `worktree`: none when a
    /// command file of the user's has taken its name.
    fn own_command<'a>(
        &self,
        worktree: &std::path::Path,
        text: &'a str,
    ) -> Option<crate::conversation_commands::Command<'a>> {
        let command = crate::conversation_commands::parse(text)?;
        let replaced = crate::commands::name_of(text)
            .is_some_and(|name| crate::commands::REPLACEABLE.contains(&name))
            && crate::commands::file_of(worktree, dirs::home_dir().as_deref(), text).is_some();
        (!replaced).then_some(command)
    }

    /// What an agent that does not read command files itself is told about
    /// the one `text` runs.
    fn command_file_instruction(
        &self,
        worktree: &std::path::Path,
        agent: &str,
        text: &str,
    ) -> Option<String> {
        if agent == "claude" {
            return None;
        }
        let body = crate::commands::expand(worktree, dirs::home_dir().as_deref(), text)?;
        Some(format!(
            "The message below runs a command the user saved. Do what the command says:\n\n{body}"
        ))
    }

    /// Send a follow-up to a session, queued if its agent is still working.
    fn send_message(&mut self, id: &SessionId, text: String) -> Result<Response, RpcError> {
        use crate::conversation_commands::{self as conversation, Command};
        let stored = self.session(id)?;
        let worktree = self.worktree(&stored.workspace)?.path;
        let command = self.own_command(&worktree, &text);
        match command {
            Some(Command::ClearGoal) => {
                conversation::set_goal(&self.conn(), id, None).map_err(failed)?;
                return Ok(Response::Ack);
            }
            Some(Command::PauseGoal | Command::ResumeGoal) => {
                if conversation::goal(&self.conn(), id)
                    .map_err(failed)?
                    .is_none()
                {
                    return Err(RpcError::failed("there is no goal; set one with /goal"));
                }
                let resume = command == Some(Command::ResumeGoal);
                let turns = if resume { conversation::GOAL_TURNS } else { 0 };
                conversation::set_goal_turns(&self.conn(), id, turns).map_err(failed)?;
                // A turn that is running carries it on by itself when it ends.
                if resume && !self.sessions.is_running(id) {
                    let text = "Continue toward the goal.".to_string();
                    return self.send_plain_message(id, text, stored);
                }
                return Ok(Response::Ack);
            }
            Some(Command::Clear(rest)) => {
                if self.sessions.is_running(id) {
                    return Err(RpcError::failed(
                        "the session is still working; clear it once the turn ends",
                    ));
                }
                self.refuse_while_in_cli(id)?;
                // What was said to the old thread in the vendor's own CLI can
                // only be read while it is still this session's.
                if let Err(error) = self.catch_up(&stored) {
                    tracing::warn!(%error, session = %id, "could not read what the CLI added");
                }
                session::clear_context(&self.conn(), id).map_err(failed)?;
                if rest.is_empty() {
                    return Ok(Response::Ack);
                }
                let fresh = self.session(id)?;
                return self.send_plain_message(id, rest.to_owned(), fresh);
            }
            Some(Command::Goal(objective)) => {
                if objective.is_empty() {
                    return Err(RpcError::failed(
                        match conversation::goal(&self.conn(), id).map_err(failed)? {
                            Some(goal) => format!("the goal is: {goal}"),
                            None => "/goal needs an objective".to_string(),
                        },
                    ));
                }
                self.start_goal(id, objective)?;
                return self.send_plain_message(id, objective.to_owned(), stored);
            }
            Some(Command::Plan(request)) => {
                if request.is_empty() {
                    return Err(RpcError::failed("/plan needs something to plan"));
                }
                // Narrowing for one turn: the stored mode is not touched, so
                // the next message runs as the conversation always has.
                return self.send_turn(
                    id,
                    request.to_owned(),
                    stored,
                    Some(AccessMode::ReadOnly),
                    Some(conversation::PLAN_INSTRUCTION),
                );
            }
            Some(Command::Review(_)) => {
                return self.send_turn(
                    id,
                    text.trim().to_owned(),
                    stored,
                    Some(AccessMode::ReadOnly),
                    Some(conversation::REVIEW_INSTRUCTION),
                );
            }
            Some(Command::Init(_)) => {
                let text = text.trim().to_owned();
                let instruction = Some(conversation::INIT_INSTRUCTION);
                return self.send_turn(id, text, stored, None, instruction);
            }
            Some(Command::Compact) => {
                // An agent with a `/compact` of its own is sent it below, with
                // whatever it is to keep in mind.
                let reported = session::reported_commands(&self.conn(), id).map_err(failed)?;
                if !reported.iter().any(|name| name == "compact") {
                    return self.compact_session(id);
                }
            }
            // Claude Code's /fork: the whole conversation, carried on in a
            // new one; what follows the command is the branch's first
            // message, and the original hears none of it.
            Some(Command::Fork(rest)) => {
                let rest = rest.to_string();
                let forked = match self.fork_session(id, None, None, None, None, false)? {
                    Response::Session { session } => session,
                    other => {
                        return Err(RpcError::failed(format!(
                            "unexpected fork answer: {other:?}"
                        )));
                    }
                };
                if !rest.is_empty() {
                    self.send_message(&forked.id, rest)?;
                }
                return Ok(Response::Session { session: forked });
            }
            Some(Command::Side(question) | Command::Btw(question)) => {
                let is_btw = matches!(command, Some(Command::Btw(_)));
                if question.is_empty() && is_btw {
                    return Err(RpcError::failed("/btw needs a question"));
                }
                let entries = session::transcript(&self.conn(), id, None, None).map_err(failed)?;
                let digest =
                    crate::handoff::digest(&entries, &stored.agent, crate::handoff::DEFAULT_BUDGET);
                let instruction = if is_btw {
                    "Answer this brief question using the main conversation as context. Do not change files or carry your answer back into the main conversation."
                } else {
                    "This is a connected side conversation. Use the main conversation as context, but keep this conversation's messages separate."
                };
                let preamble = format!("{instruction}\n\n{digest}");
                let side_of = Some(SideOf {
                    session: id.clone(),
                    kind: if is_btw {
                        SideKind::Btw
                    } else {
                        SideKind::Side
                    },
                });
                if question.is_empty() {
                    let now = now();
                    let side = Session {
                        id: SessionId(uuid::Uuid::new_v4().simple().to_string()),
                        workspace: stored.workspace.clone(),
                        agent: stored.agent.clone(),
                        account: stored.account.clone(),
                        model: stored.model.clone(),
                        reasoning_effort: stored.reasoning_effort.clone(),
                        service_tier: stored.service_tier.clone(),
                        state: SessionState::Idle,
                        title: Some("Side chat".into()),
                        summary: None,
                        vendor_session_id: None,
                        access_mode: stored.access_mode,
                        origin: None,
                        side_of,
                        created_at: now,
                        updated_at: now,
                    };
                    let conn = self.conn();
                    session::insert(&conn, &side).map_err(failed)?;
                    session::set_handoff(&conn, &side.id, &preamble).map_err(failed)?;
                    session::copy_subdirectory(&conn, id, &side.id).map_err(failed)?;
                    self.events.emit(DaemonEvent::SessionStarted {
                        session: Box::new(side.clone()),
                    });
                    return Ok(Response::Session { session: side });
                }
                return self.start_session_with_context(
                    stored.workspace.clone(),
                    &stored.agent,
                    question.to_owned(),
                    stored.model.clone(),
                    stored.reasoning_effort.clone(),
                    stored.service_tier.clone(),
                    Some(stored.account.clone()),
                    if is_btw {
                        AccessMode::ReadOnly
                    } else {
                        stored.access_mode
                    },
                    None,
                    Some(preamble),
                    None,
                    None,
                    side_of,
                );
            }
            None => {}
        }
        let instruction = self.command_file_instruction(&worktree, &stored.agent, &text);
        self.send_turn(id, text, stored, None, instruction.as_deref())
    }

    /// Send ordinary text after any Ginka-owned command has been handled.
    fn send_plain_message(
        &mut self,
        id: &SessionId,
        text: String,
        stored: Session,
    ) -> Result<Response, RpcError> {
        self.send_turn(id, text, stored, None, None)
    }

    /// Send a turn, optionally narrowed to `mode` and with `instruction`
    /// ahead of the prompt — for this turn only. A wider mode than the
    /// conversation's is never used: widening is the restart N2 reserves.
    fn send_turn(
        &mut self,
        id: &SessionId,
        text: String,
        stored: Session,
        mode: Option<AccessMode>,
        instruction: Option<&str>,
    ) -> Result<Response, RpcError> {
        use crate::conversation_commands as conversation;
        self.refuse_while_in_cli(id)?;
        let worktree = self.worktree(&stored.workspace)?;
        let driver = self.driver(&stored.agent)?;
        // The thread may have gone on in the vendor's own CLI. What was said
        // there is put in the transcript before what is said now; the agent
        // remembers it either way, so not being able to read it stops nothing.
        if !self.sessions.is_running(id)
            && let Err(error) = self.catch_up(&stored)
        {
            tracing::warn!(%error, session = %id, "could not read what the CLI added");
        }
        // What a conversation moved from another agent still owes it: the
        // digest rides in front of the first prompt, once, and only while
        // the agent has no thread of its own to have read it in.
        let mut preamble = match stored.vendor_session_id {
            None => session::handoff(&self.conn(), id).map_err(failed)?,
            Some(_) => None,
        };
        // An agent runs its own command only when the message opens with it.
        let runs_its_own = match crate::commands::name_of(&text) {
            Some(name) => session::reported_commands(&self.conn(), id)
                .map_err(failed)?
                .iter()
                .any(|reported| reported == name),
            None => false,
        };
        if let Some(objective) = conversation::goal(&self.conn(), id)
            .map_err(failed)?
            .filter(|_| !runs_its_own)
        {
            let instruction = conversation::goal_preamble(&objective);
            preamble = Some(match preamble {
                Some(prior) => format!("{prior}\n\n{instruction}"),
                None => instruction,
            });
        }
        if let Some(instruction) = instruction {
            preamble = Some(match preamble {
                Some(prior) => format!("{prior}\n\n{instruction}"),
                None => instruction.to_string(),
            });
        }
        let narrower = mode.filter(|mode| mode.is_narrower_than(stored.access_mode));
        let place = self.session_dir(id, &worktree.path)?;
        let mut spec = SessionSpec::new(place, self.expand_attachments(&text))
            .with_attachments(self.paths.attachments())
            .with_model(stored.model.clone())
            .with_model_added(self.is_added_model(&stored.agent, stored.model.as_deref()))
            .with_reasoning_effort(stored.reasoning_effort.clone())
            .with_service_tier(stored.service_tier.clone())
            // The conversation's mode, or a narrower one for this turn: only
            // the user widens it, by changing the conversation's.
            .with_access_mode(narrower.unwrap_or(stored.access_mode))
            .with_narrowed(narrower.is_some())
            .with_preamble(preamble)
            .with_skills(self.skill_calls(&worktree, &stored))
            .with_folders(self.folders_of(&worktree)?)
            .with_mcp_servers(self.mcp_servers(&worktree.path, id))
            // A fork's first turn branches the thread it shares with the
            // original instead of continuing it.
            .with_fork_thread(
                stored.vendor_session_id.is_some()
                    && session::fork_thread(&self.conn(), id).map_err(failed)?,
            );
        // The same login the conversation started on: the vendor's thread
        // lives in its directory (`docs/accounts.md` §5).
        for (key, value) in self.account_layer(driver.as_ref(), &stored.account)? {
            spec = spec.with_env(key, value);
        }
        if stored.vendor_session_id.is_none()
            && session::transcript(&self.conn(), id, None, Some(1))
                .map_err(failed)?
                .is_empty()
        {
            self.sessions
                .start(id.clone(), driver, spec)
                .map_err(failed)?;
        } else {
            self.sessions
                .send(id.clone(), driver, spec, stored.vendor_session_id)
                .map_err(failed)?;
        }
        Ok(Response::Ack)
    }

    /// Record a ticket and tell every window, so the card appears while the
    /// agent that raised it is still working.
    fn raise_ticket(
        &mut self,
        workspace: Option<WorkspaceId>,
        from_session: Option<SessionId>,
        title: &str,
        summary: &str,
        prompt: &str,
    ) -> Result<Response, RpcError> {
        let from = from_session
            .as_ref()
            .map(|id| self.session(id))
            .transpose()?;
        let workspace = match (workspace, &from) {
            (Some(workspace), _) => workspace,
            (None, Some(from)) => from.workspace.clone(),
            (None, None) => {
                return Err(RpcError::failed(
                    "a ticket needs a workspace, or a session to take it from",
                ));
            }
        };
        self.worktree(&workspace)?;
        let ticket = crate::tickets::raise(
            &self.conn(),
            crate::tickets::NewTicket {
                workspace: &workspace,
                from_session: from_session.as_ref(),
                title,
                summary,
                prompt,
            },
            now(),
        )
        .map_err(failed)?;
        self.events.emit(DaemonEvent::TicketsChanged { workspace });
        Ok(Response::Ticket { ticket })
    }

    /// Start a session from an open ticket.
    ///
    /// The agent is the raising session's unless one is named, so a ticket a
    /// Claude session raised is picked up by Claude; a ticket raised from the
    /// command line falls back to the first agent on offer. With a branch the
    /// work gets its own worktree, cut from the project's default branch.
    fn start_ticket(
        &mut self,
        id: &str,
        agent: Option<String>,
        branch: Option<String>,
    ) -> Result<Response, RpcError> {
        let ticket = crate::tickets::get(&self.conn(), id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::not_found(format!("no ticket with id {id}")))?;
        if ticket.state != ginka_protocol::model::TicketState::Open {
            return Err(RpcError::failed(crate::tickets::already(&ticket)));
        }
        let from = ticket
            .from_session
            .as_ref()
            .and_then(|from| session::get(&self.conn(), from).ok().flatten());
        let agent = agent
            .or_else(|| from.as_ref().map(|from| from.agent.clone()))
            .or_else(|| self.drivers.ids().first().map(|id| id.to_string()))
            .ok_or_else(|| RpcError::failed("no agent is available to start the ticket"))?;
        let workspace = match branch.filter(|branch| !branch.trim().is_empty()) {
            None => ticket.workspace.clone(),
            Some(branch) => {
                let project = self.worktree(&ticket.workspace)?.project;
                match self.handle(Request::CreateWorkspace {
                    project,
                    branch,
                    base: None,
                })? {
                    Response::Workspace { workspace } => workspace.worktree.workspace_id(),
                    other => {
                        return Err(RpcError::failed(format!("unexpected answer {other:?}")));
                    }
                }
            }
        };
        let access_mode = from
            .as_ref()
            .map(|from| from.access_mode)
            .unwrap_or_default();
        let Response::Session { session } = self.start_session(
            workspace,
            &agent,
            ticket.prompt.clone(),
            None,
            None,
            None,
            None,
            access_mode,
            None,
        )?
        else {
            return Err(RpcError::failed("the session did not start"));
        };
        crate::tickets::close(
            &self.conn(),
            id,
            ginka_protocol::model::TicketState::Started,
            Some(&session.id),
            now(),
        )
        .map_err(failed)?;
        self.events.emit(DaemonEvent::TicketsChanged {
            workspace: ticket.workspace,
        });
        Ok(Response::Session { session })
    }

    /// Send one session's words to another, saying who they are from and how
    /// to answer: an agent that receives an unsigned prompt takes it for the
    /// reader's and has no way to reply.
    fn message_session(
        &mut self,
        from: &SessionId,
        to: &SessionId,
        text: &str,
    ) -> Result<Response, RpcError> {
        if from == to {
            return Err(RpcError::failed("a session cannot message itself"));
        }
        let sender = self.session(from)?;
        self.session(to)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(RpcError::failed("the message is empty"));
        }
        self.send_message(to, framed_message(&sender, text))
    }

    /// Set a goal that starts its own turns until it is met.
    fn start_goal(&self, session: &SessionId, objective: &str) -> Result<(), RpcError> {
        use crate::conversation_commands as conversation;
        let conn = self.conn();
        conversation::set_goal(&conn, session, Some(objective)).map_err(failed)?;
        conversation::set_goal_turns(&conn, session, conversation::GOAL_TURNS).map_err(failed)
    }

    /// Send the front of an idle session's queue, the way a follow-up is sent.
    fn dispatch_front(&mut self, session: &SessionId) -> Result<(), RpcError> {
        if let Some(message) = self.sessions.take_front(session) {
            self.send_message(session, message.text)?;
        }
        Ok(())
    }

    /// Compact one provider thread as its own resumed turn.
    ///
    /// Refusing active sessions is load-bearing: a compact command must never
    /// be steered into, or queued behind, ordinary work where it could be
    /// interpreted as user text at the wrong boundary.
    fn compact_session(&mut self, id: &SessionId) -> Result<Response, RpcError> {
        let stored = self.session(id)?;
        if self.sessions.is_running(id) {
            return Err(RpcError::failed(
                "the session is still working; compact after the turn finishes",
            ));
        }
        if stored.vendor_session_id.is_none() {
            return Err(RpcError::failed(
                "the session has no provider thread to compact",
            ));
        }
        let vendor_session_id = stored.vendor_session_id.as_deref().expect("checked above");
        let worktree = self.worktree(&stored.workspace)?;
        let driver = self.driver(&stored.agent)?;
        let mut spec = SessionSpec::new(self.session_dir(id, &worktree.path)?, "")
            .with_model(stored.model.clone())
            .with_model_added(self.is_added_model(&stored.agent, stored.model.as_deref()))
            .with_reasoning_effort(stored.reasoning_effort.clone())
            .with_service_tier(stored.service_tier.clone())
            .with_access_mode(stored.access_mode)
            .with_folders(self.folders_of(&worktree)?)
            .with_mcp_servers(self.mcp_servers(&worktree.path, id));
        for (key, value) in self.account_layer(driver.as_ref(), &stored.account)? {
            spec = spec.with_env(key, value);
        }
        self.sessions
            .compact(id.clone(), driver, spec, vendor_session_id)
            .map_err(failed)?;
        Ok(Response::Ack)
    }

    /// Turn every attachment reference in a message into a path the agent can
    /// open. Text with no references comes back unchanged.
    fn expand_attachments(&self, text: &str) -> String {
        crate::attachment::expand_references(
            text,
            &crate::attachment::AttachmentStore::new(self.paths.attachments()),
        )
    }

    /// Reserve every overlapping workspace while a guarded undo runs off the
    /// service lock. An alias or nested workspace cannot start a writer meanwhile.
    fn plan_undo(&mut self, id: &CheckpointId) -> Result<Step, RpcError> {
        let (worktree, parts) = self.parts_of(id)?;
        let mut evidence = Vec::new();
        for (index, (part, path)) in parts.iter().enumerate() {
            match checkpoint::undo_state(&self.conn(), &part.id).map_err(failed)? {
                Some(state) => evidence.push((path.clone(), state)),
                None if index == 0 => {
                    return Err(RpcError::failed(
                        "this checkpoint has no supported turn undo evidence",
                    ));
                }
                // It was taken with the rest only because the turn left this
                // repository as it was ([`checkpoint::capture_all`]).
                None => {}
            }
        }
        let own = worktree.workspace_id();
        let mut affected = vec![own.clone()];
        for project in self.projects()? {
            // Drop the database guard before looking up each workspace again.
            let worktrees = project::list_worktrees(&self.conn(), &project.name).map_err(failed)?;
            for other in worktrees {
                if other.cleaned_at.is_some() {
                    continue;
                }
                // An agent can also be at work here from a project that has
                // this folder among its own.
                let folders =
                    repositories::folders(&self.conn(), &project, &other).map_err(failed)?;
                let reaches = |root: &std::path::PathBuf| {
                    parts
                        .iter()
                        .any(|(_, path)| checkpoint::undo::paths_overlap(path, root))
                };
                if reaches(&other.path) || folders.iter().any(reaches) {
                    let workspace = other.workspace_id();
                    self.worktree(&workspace)?;
                    if !affected.contains(&workspace) {
                        affected.push(workspace);
                    }
                }
            }
        }
        self.refuse_while_running(|workspace| affected.contains(workspace))?;
        for workspace in &affected {
            self.busy.insert(workspace.clone(), "being undone");
        }
        let whole = parts[0].0.id.clone();
        Ok(Step::Away(Box::new(move || {
            // Every repository is asked before any is changed.
            let checked = evidence.iter().try_for_each(|(path, state)| {
                checkpoint::Checkpoints::new(path)
                    .check_undo(state)
                    .with_context(|| format!("in {}", path.display()))
            });
            let kept = match checked {
                Ok(()) => keep_parts(&parts, "before undoing"),
                Err(error) => (Vec::new(), Err(error)),
            };
            let undone = kept.1.and_then(|()| {
                each_repository(&evidence, |path, state| {
                    checkpoint::Checkpoints::new(path).undo_turn(state)
                })
            });
            let kept = kept.0;
            Box::new(move |service: &mut Service| {
                for workspace in affected {
                    service.busy.remove(&workspace);
                }
                store_parts(&service.conn(), &kept).map_err(failed)?;
                undone.map_err(failed_because)?;
                checkpoint::forget_undo(&service.conn(), &whole).map_err(failed)?;
                service.events.emit(DaemonEvent::WorkspacesChanged {
                    project: worktree.project.clone(),
                });
                Ok(Response::Ack)
            })
        })))
    }

    /// The checkpoint `id` belongs to, one part for each repository the
    /// workspace has a worktree of, and where each of them is. The first is
    /// the workspace's own.
    #[allow(clippy::type_complexity)]
    fn parts_of(
        &self,
        id: &CheckpointId,
    ) -> Result<(Worktree, Vec<(Checkpoint, std::path::PathBuf)>), RpcError> {
        let parts = checkpoint::together(&self.conn(), id).map_err(failed)?;
        let first = parts
            .first()
            .ok_or_else(|| RpcError::not_found(format!("no checkpoint with id {}", id.0)))?;
        let worktree = self.worktree(&first.workspace)?;
        let own = repositories::own(&self.conn(), &worktree).map_err(failed)?;
        let parts = parts
            .into_iter()
            .map(|part| {
                let path = match part.workspace.repository() {
                    None => worktree.path.clone(),
                    Some(name) => own
                        .iter()
                        .find(|known| known.name == name)
                        .filter(|known| repositories::is_checked_out(&known.path))
                        .map(|known| known.path.clone())
                        .ok_or_else(|| {
                            RpcError::failed(format!("{} is not there any more", part.workspace))
                        })?,
                };
                Ok((part, path))
            })
            .collect::<Result<_, RpcError>>()?;
        Ok((worktree, parts))
    }

    /// Put a workspace back to the state a checkpoint captured, in every
    /// repository it has a worktree of.
    ///
    /// Restoring is destructive — files written since are removed — so the
    /// state being replaced is snapshotted first. A rewind must never be the
    /// thing that loses work, including work the user wanted after all.
    ///
    /// Both the snapshot and the rewind read and write the whole worktree, so
    /// they run without the service held; the workspace answers "being
    /// restored" to every other request meanwhile, and the snapshot is stored
    /// afterwards — even if the rewind then failed.
    fn plan_restore(&mut self, id: &CheckpointId) -> Result<Step, RpcError> {
        let (worktree, parts) = self.parts_of(id)?;
        let workspace = worktree.workspace_id();
        self.busy.insert(workspace.clone(), "being restored");
        Ok(Step::Away(Box::new(move || {
            let (kept, all_kept) = keep_parts(&parts, "before restoring");
            // Nothing is rewound unless what it replaces was kept.
            let restored = all_kept.and_then(|()| {
                let commits: Vec<_> = parts
                    .into_iter()
                    .map(|(part, path)| (path, part.commit))
                    .collect();
                each_repository(&commits, |path, commit| git::restore_snapshot(path, commit))
            });
            Box::new(move |service: &mut Service| {
                service.busy.remove(&workspace);
                store_parts(&service.conn(), &kept).map_err(failed)?;
                restored.map_err(failed_because)?;
                service.events.emit(DaemonEvent::WorkspacesChanged {
                    project: worktree.project.clone(),
                });
                Ok(Response::Ack)
            })
        })))
    }

    /// Ask what the user might say next in `id`, on a thread of its own, and
    /// push it when it lands.
    fn suggest_prompt(&mut self, id: SessionId) -> Result<Response, RpcError> {
        let session = self.session(&id)?;
        if matches!(
            session.state,
            SessionState::Starting | SessionState::Running | SessionState::AwaitingInput
        ) {
            return Err(RpcError::failed("the agent is still working"));
        }
        let entries =
            session::transcript_tail(&self.conn(), &id, None, crate::suggestion::MAX_ENTRIES)
                .map_err(failed)?;
        let at = session::last_prompt_at(&self.conn(), &id).map_err(failed)?;
        {
            let mut known = self.suggestions.lock().unwrap_or_else(|e| e.into_inner());
            match known.get(&id) {
                // Being asked already: that answer goes to everyone.
                Some((seq, None)) if *seq == at => return Ok(Response::Ack),
                Some((seq, Some(text))) if *seq == at => {
                    self.events.emit(DaemonEvent::PromptSuggested {
                        session: id,
                        text: text.clone(),
                        error: None,
                    });
                    return Ok(Response::Ack);
                }
                _ => {}
            }
            known.insert(id.clone(), (at, None));
        }
        let asked = (|| {
            let driver = self.driver(&session.agent)?;
            let env = self.account_layer(driver.as_ref(), &session.account)?;
            let worktree = self.worktree(&session.workspace)?;
            Ok((driver, env, worktree))
        })();
        let (driver, env, worktree) = match asked {
            Ok(asked) => asked,
            Err(error) => {
                self.forget_suggestion(&id);
                return Err(error);
            }
        };
        let events = self.events.clone();
        let known = self.suggestions.clone();
        let conn = self.conn.clone();
        std::thread::spawn(move || {
            let outcome =
                crate::suggestion::generate(driver.as_ref(), &worktree.path, &env, &entries);
            // What was said since makes it a suggestion for an older moment.
            let now = session::last_prompt_at(&conn.lock().unwrap_or_else(|e| e.into_inner()), &id)
                .unwrap_or(0);
            let (text, error) = match outcome {
                Ok(text) => (text.filter(|_| now == at), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            {
                let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
                // Not where a later question has taken the place.
                if known.get(&id).is_some_and(|(seq, _)| *seq == at) {
                    if error.is_some() || now != at {
                        known.remove(&id);
                    } else {
                        known.insert(id.clone(), (at, Some(text.clone())));
                    }
                }
            }
            events.emit(DaemonEvent::PromptSuggested {
                session: id,
                text,
                error,
            });
        });
        Ok(Response::Ack)
    }

    /// Let go of the suggestion made for `id`, or of its place.
    fn forget_suggestion(&self, id: &SessionId) {
        self.suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    /// The workspace of `project` that has `branch` checked out.
    fn holder_of(&self, project: &ProjectName, branch: &str) -> Option<WorkspaceId> {
        project::list_worktrees(&self.conn(), project)
            .unwrap_or_default()
            .into_iter()
            .find(|worktree| worktree.branch == branch)
            .map(|worktree| worktree.workspace_id())
    }

    /// Whether the workspace's pull request was merged, when last read.
    fn is_merged(&self, workspace: &WorkspaceId) -> bool {
        self.pull_requests
            .get(workspace)
            .is_some_and(|known| known.state == ginka_protocol::model::PullRequestState::Merged)
    }

    /// What a branch's own work is told from: the branch asked for, else the
    /// one it is stacked on, else the default branch.
    fn base_of(&self, worktree: &Worktree, asked: Option<&str>) -> Result<Base, RpcError> {
        if let Some(asked) = asked {
            return Ok(Base::Branch(asked.to_string()));
        }
        if let Some(layer) = stack::of(&self.conn(), worktree).map_err(failed)? {
            return Ok(Base::Layer(layer));
        }
        Ok(Base::Branch(self.default_branch_of(worktree)?))
    }

    /// The branch a pull request of this one is to be against when that is
    /// not the default: what it is stacked on, which the host has to have.
    fn pull_request_base(&self, workspace: &WorkspaceId) -> Result<Option<String>, RpcError> {
        let worktree = self.checkout_of(workspace)?;
        let Some(layer) = stack::of(&self.conn(), &worktree).map_err(failed)? else {
            return Ok(None);
        };
        let parent = layer.parent;
        if self
            .holder_of(&worktree.project, &parent)
            .is_some_and(|holder| self.is_merged(&holder))
        {
            return Err(RpcError::failed(format!(
                "{parent}, which {workspace} is stacked on, was merged; restack it first"
            )));
        }
        if !git::is_published(&worktree.path, &parent) {
            return Err(RpcError::failed(format!(
                "{parent}, which {workspace} is stacked on, was never pushed; open its pull \
                 request first"
            )));
        }
        Ok(Some(parent))
    }

    /// Cut a worktree from another workspace's branch and stack it there.
    fn stack_workspace(&mut self, on: &WorkspaceId, branch: String) -> Result<Step, RpcError> {
        let under = self.worktree(on)?;
        if under.branch == "HEAD" {
            return Err(RpcError::failed(format!(
                "{on} is on no branch to build on"
            )));
        }
        if under.branch == branch {
            return Err(RpcError::failed(format!("{on} has {branch} already")));
        }
        let making = self.begin(Request::CreateWorkspace {
            project: under.project.clone(),
            branch,
            base: Some(under.branch.clone()),
        });
        let on = on.clone();
        let stacked = move |service: &mut Service, made: Result<Response, RpcError>| {
            let Response::Workspace { workspace } = made? else {
                return Err(RpcError::failed("no workspace was made"));
            };
            let id = workspace.id();
            // Work cut from the default branch is not a stack.
            if under.branch != service.default_branch_of(&under)? {
                service.set_stacked_on(&id, Some(&on))?;
            }
            Ok(Response::Workspace {
                workspace: service.summarize(service.worktree(&id)?),
            })
        };
        Ok(match making {
            Step::Done(made) => Step::Done(stacked(self, made)),
            Step::Away(work) => Step::Away(Box::new(move || {
                let finish = work();
                Box::new(move |service: &mut Service| {
                    let made = finish(service);
                    stacked(service, made)
                })
            })),
        })
    }

    /// Record what a workspace is stacked on, or that it is on nothing.
    fn set_stacked_on(
        &mut self,
        workspace: &WorkspaceId,
        on: Option<&WorkspaceId>,
    ) -> Result<Response, RpcError> {
        let worktree = self.worktree(workspace)?;
        match on {
            None => {
                stack::forget(&self.conn(), &worktree.project, &worktree.name).map_err(failed)?
            }
            Some(on) => {
                let under = self.worktree(on)?;
                if under.project != worktree.project {
                    return Err(RpcError::failed(format!(
                        "{on} and {workspace} are not of one project"
                    )));
                }
                if under.branch == "HEAD" || worktree.branch == "HEAD" {
                    return Err(RpcError::failed("only a branch can be in a stack"));
                }
                let default = self.default_branch_of(&worktree)?;
                if under.branch == default || worktree.branch == default {
                    return Err(RpcError::failed(format!(
                        "{default} is the default branch, which every stack is on"
                    )));
                }
                let layers = self.layers_of(&worktree.project)?;
                let mut below = Some(under.branch.clone());
                let mut steps = 0;
                while let Some(branch) = below {
                    if branch == worktree.branch || steps > layers.len() {
                        return Err(RpcError::failed(format!(
                            "{on} is itself stacked on {workspace}"
                        )));
                    }
                    steps += 1;
                    below = layers
                        .iter()
                        .find(|(_, layer)| layer.branch == branch)
                        .map(|(_, layer)| layer.parent.clone());
                }
                let parent_commit =
                    git::fork_point(&worktree.path, &under.branch).map_err(failed)?;
                let layer = stack::Layer {
                    workspace: worktree.name.clone(),
                    branch: worktree.branch.clone(),
                    parent: under.branch,
                    parent_commit,
                };
                stack::record(&self.conn(), &worktree.project, &layer).map_err(failed)?;
            }
        }
        self.events.emit(DaemonEvent::WorkspacesChanged {
            project: worktree.project,
        });
        Ok(Response::Ack)
    }

    /// The stacked workspaces of a project.
    fn layers_of(&self, project: &ProjectName) -> Result<Vec<(Worktree, stack::Layer)>, RpcError> {
        let conn = self.conn();
        let worktrees = project::list_worktrees(&conn, project).map_err(failed)?;
        stack::layers(&conn, worktrees).map_err(failed)
    }

    /// Put a workspace's stack back in order ([`stack::restack`]), with its
    /// worktrees reserved meanwhile.
    fn restack(&mut self, workspace: &WorkspaceId, push: bool) -> Result<Step, RpcError> {
        let worktree = self.worktree(workspace)?;
        let layers = self.layers_of(&worktree.project)?;
        // Its record knows the branch a rebase in it has detached from.
        let branch = layers
            .iter()
            .find(|(known, _)| known.name == worktree.name)
            .map_or(&worktree.branch, |(_, layer)| &layer.branch);
        let members = stack::around(&layers, branch);
        if members.is_empty() {
            return Err(RpcError::failed(format!("{workspace} is not in a stack")));
        }
        let reserved: Vec<WorkspaceId> = members
            .iter()
            .map(|(worktree, _)| worktree.workspace_id())
            .collect();
        for id in &reserved {
            if let Some(doing) = self.busy.get(id) {
                return Err(RpcError::failed(format!("{id} is {doing}")));
            }
        }
        self.refuse_while_running(|workspace| reserved.contains(workspace))?;
        for id in &reserved {
            self.busy.insert(id.clone(), "being restacked");
        }
        let project = self.project(&worktree.project)?;
        Ok(Step::Away(Box::new(move || {
            let host = git::has_origin(&project.path).then(|| stack::GitHub(project.path.clone()));
            let outcome = stack::restack(
                &project.path,
                &project.default_branch,
                &members,
                host.as_ref().map(|host| host as &dyn stack::Host),
                push,
            );
            Box::new(move |service: &mut Service| {
                for id in &reserved {
                    service.busy.remove(id);
                }
                let outcome = outcome.map_err(failed_because)?;
                for (workspace, layer) in &outcome.records {
                    match layer {
                        Some(layer) => stack::record(&service.conn(), &project.name, layer),
                        None => stack::forget(&service.conn(), &project.name, workspace),
                    }
                    .map_err(failed)?;
                }
                service.events.emit(DaemonEvent::WorkspacesChanged {
                    project: project.name.clone(),
                });
                Ok(Response::Restacked {
                    outcome: outcome.restacked,
                })
            })
        })))
    }

    /// Write a pull request's details on a cheap model and open it with them,
    /// off the request path; the outcome is pushed as `PullRequestOpened`.
    /// The agent and login are chosen as for a commit message.
    fn create_generated_pull_request(
        &mut self,
        workspace: WorkspaceId,
        agent: Option<&str>,
        draft: bool,
    ) -> Result<Response, RpcError> {
        let worktree = self.checkout_of(&workspace)?;
        let against = self.pull_request_base(&workspace)?;
        let base = self.base_of(&worktree, None)?;
        let latest =
            session::latest_for_workspace(&self.conn(), &workspace.workspace()).map_err(failed)?;
        let agent = agent
            .map(str::to_string)
            .or_else(|| latest.as_ref().map(|session| session.agent.clone()))
            .unwrap_or_else(|| "claude".to_string());
        let driver = self.driver(&agent)?;
        let account = match latest.filter(|session| session.agent == driver.id()) {
            Some(session) => session.account,
            None => {
                crate::account::resolve(&self.settings, driver.id(), None).map_err(account_error)?
            }
        };
        let env = self.account_layer(driver.as_ref(), &account)?;
        let events = self.events.clone();
        let project = worktree.project.clone();
        std::thread::spawn(move || {
            let outcome = base
                .fork(&worktree.path)
                .and_then(|fork| {
                    crate::pr_details::generate(
                        driver.as_ref(),
                        &worktree.path,
                        &env,
                        &fork,
                        base.branch(),
                    )
                })
                .and_then(|details| {
                    git::create_pull_request_with(
                        &worktree.path,
                        draft,
                        Some((&details.title, &details.body)),
                        against.as_deref(),
                    )
                });
            let (url, error) = match outcome {
                Ok(url) => (Some(url), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            if url.is_some() {
                events.emit(DaemonEvent::WorkspacesChanged { project });
            }
            events.emit(DaemonEvent::PullRequestOpened {
                workspace,
                url,
                error,
            });
        });
        Ok(Response::Ack)
    }

    /// Write a commit message for a workspace on a thread of its own, and
    /// push it when it lands (§3.3 N9).
    ///
    /// Not answered inline: the service serialises requests, and a model
    /// that takes thirty seconds would hold every window's next tick for
    /// as long. The driver is the one named, else the workspace's latest
    /// session's — the agent that did the work is the natural one to
    /// describe it — else `claude`; the login follows the same session
    /// where it matches, because that is the one known to be signed in.
    fn generate_commit_message(
        &mut self,
        workspace: WorkspaceId,
        generation_id: Option<String>,
        agent: Option<&str>,
        staged: bool,
        paths: Vec<String>,
    ) -> Result<Response, RpcError> {
        if staged && !paths.is_empty() {
            return Err(RpcError::failed(
                "selected files cannot be combined with staged-only",
            ));
        }
        let worktree = self.checkout_of(&workspace)?;
        let latest =
            session::latest_for_workspace(&self.conn(), &workspace.workspace()).map_err(failed)?;
        let agent = agent
            .map(str::to_string)
            .or_else(|| latest.as_ref().map(|session| session.agent.clone()))
            .unwrap_or_else(|| "claude".to_string());
        let driver = self.driver(&agent)?;
        let account = match latest.filter(|session| session.agent == driver.id()) {
            Some(session) => session.account,
            None => {
                crate::account::resolve(&self.settings, driver.id(), None).map_err(account_error)?
            }
        };
        let env = self.account_layer(driver.as_ref(), &account)?;
        let events = self.events.clone();
        std::thread::spawn(move || {
            let outcome = (if paths.is_empty() {
                crate::commit::describe(&worktree.path, staged)
            } else {
                git::describe_selected(&worktree.path, &paths)
            })
            .and_then(|(files, diff)| {
                crate::commit::generate(driver.as_ref(), &worktree.path, &env, &files, &diff)
            });
            let (message, error) = match outcome {
                Ok(message) => (Some(message.to_git_message()), None),
                Err(error) => (None, Some(format!("{error:#}"))),
            };
            events.emit(DaemonEvent::CommitMessageGenerated {
                workspace,
                generation_id,
                message,
                error,
            });
        });
        Ok(Response::Ack)
    }

    /// Where an agent in `worktree` finds skills.
    fn skill_roots(&self, worktree: &Worktree) -> Vec<crate::skills::SkillRoot> {
        crate::skills::default_roots(
            self.home().as_deref(),
            &[(worktree.project.0.clone(), worktree.path.clone())],
        )
    }

    /// The skills a prompt to `session` in `worktree` can call, and the
    /// repositories and conversations it can name.
    fn skill_calls(
        &self,
        worktree: &Worktree,
        session: &Session,
    ) -> crate::skill_calls::SkillCalls {
        let account = &session.account;
        // On its own, so the connection is let go of before it is next asked.
        let database = self.conn().path().map(std::path::PathBuf::from);
        let citations = database
            .filter(|path| !path.as_os_str().is_empty() && session.origin.is_none())
            .map(|database| crate::citations::Citations {
                database,
                session: session.id.clone(),
            });
        crate::skill_calls::SkillCalls {
            roots: self.skill_roots(worktree),
            login_home: (!account.is_default())
                .then(|| crate::account::home(&self.settings, &self.paths, account)),
            citations,
            repositories: self
                .repositories_of(worktree)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "could not read the repositories a prompt may name");
                    Vec::new()
                })
                .into_iter()
                .map(|known| (known.name, known.path))
                .collect(),
        }
    }

    /// The skill library: the user's roots and every project's, or one
    /// project's when named (`docs/roadmap.md` §3.3 N11).
    fn skills(
        &self,
        project: Option<&ProjectName>,
    ) -> Result<crate::skills::SkillCatalog, RpcError> {
        let projects: Vec<(String, std::path::PathBuf)> = match project {
            Some(name) => {
                let found = self
                    .projects()?
                    .into_iter()
                    .find(|project| &project.name == name)
                    .ok_or_else(|| RpcError::not_found(format!("no project named {name}")))?;
                vec![(found.name.0.clone(), found.path.clone())]
            }
            None => self
                .projects()?
                .into_iter()
                .map(|project| (project.name.0.clone(), project.path.clone()))
                .collect(),
        };
        // The user's skills live in their home, which is theirs rather than
        // Ginka's `GINKA_HOME`.
        let roots = crate::skills::default_roots(self.home().as_deref(), &projects);
        crate::skills::discover(&roots).map_err(failed)
    }

    /// Resolve a session, or say it is not there.
    /// Record the worktrees [`repositories::check_out_all`] made, set each up
    /// as its repository asks, and answer with the workspace's summary.
    fn adopt_worktree(
        &mut self,
        project: &Project,
        made: &repositories::CheckedOut,
        branch: &str,
    ) -> Result<Response, RpcError> {
        let path = made.path.as_path();
        registry::sync_worktrees(&self.conn(), project).map_err(failed)?;
        self.events.emit(DaemonEvent::WorkspacesChanged {
            project: project.name.clone(),
        });
        let worktree = project::list_worktrees(&self.conn(), &project.name)
            .map_err(failed)?
            .into_iter()
            .find(|worktree| worktree.path == path || worktree.branch == branch)
            .ok_or_else(|| {
                RpcError::failed(format!(
                    "created {} but git did not report it as a worktree",
                    path.display()
                ))
            })?;
        repositories::record(&self.conn(), &worktree, &made.repositories).map_err(failed)?;
        self.set_up(&project.path, &worktree.path, &worktree)?;
        for repository in &made.repositories {
            self.set_up(&repository.folder, &repository.path, &worktree)?;
        }
        Ok(Response::Workspace {
            workspace: self.summarize(worktree),
        })
    }

    /// Everything a diff needs from the database, worked out under the
    /// lock, so that git can be read without it ([`ChangesPlan::read`]).
    fn plan_changes(
        &self,
        workspace: WorkspaceId,
        source: ChangeSource,
        context_lines: Option<u8>,
    ) -> Result<ChangesPlan, RpcError> {
        let context_lines = context_lines.unwrap_or(3);
        if context_lines > 25 {
            return Err(RpcError::failed("diff context exceeds 25 lines"));
        }
        let worktree = self.checkout_of(&workspace)?;
        let checkpoint_in_workspace = |checkpoint: &CheckpointId| {
            checkpoint::get(&self.conn(), checkpoint)
                .map_err(failed)?
                .filter(|stored| stored.workspace == workspace)
                .ok_or_else(|| {
                    RpcError::not_found(format!(
                        "no checkpoint with id {} in workspace {}",
                        checkpoint.0, workspace.0
                    ))
                })
        };
        let diff = match &source {
            // A checkpoint names a commit, and the commit is what git can be
            // asked about.
            ChangeSource::SinceCheckpoint { checkpoint } => {
                DiffPlan::Since(checkpoint_in_workspace(checkpoint)?.commit)
            }
            ChangeSource::Turn { checkpoint } => {
                let stored = checkpoint_in_workspace(checkpoint)?;
                match checkpoint::turn_commits(&self.conn(), &stored.id).map_err(failed)? {
                    Some((start, end)) => DiffPlan::Between(start, end),
                    None => {
                        return Err(RpcError::not_found(format!(
                            "checkpoint {} has no saved turn start",
                            checkpoint.0
                        )));
                    }
                }
            }
            ChangeSource::Branch { base } => {
                DiffPlan::ForkOf(self.base_of(&worktree, base.as_deref())?)
            }
            other => DiffPlan::Worktree(other.clone()),
        };
        // Orca's line attribution, for diffs of the worktree: the turns whose
        // added lines may be in it, newest first, and which of them were
        // read before. Which are since the last commit is git's to say.
        let turns = if matches!(source, ChangeSource::Uncommitted | ChangeSource::Unstaged) {
            let conn = self.conn();
            let turns: Vec<Turn> = checkpoint::list(&conn, &workspace)
                .unwrap_or_default()
                .iter()
                .filter(|checkpoint| checkpoint.has_turn_start)
                .filter_map(|checkpoint| {
                    let (start, end) = checkpoint::turn_commits(&conn, &checkpoint.id)
                        .ok()
                        .flatten()?;
                    Some(Turn {
                        created_at: checkpoint.created_at,
                        known: self.turn_lines.contains(&start, &end),
                        start,
                        end,
                    })
                })
                .collect();
            Some(turns)
        } else {
            None
        };
        Ok(ChangesPlan {
            path: worktree.path,
            source,
            context_lines,
            diff,
            turns,
        })
    }

    /// Run `provider`'s own CLI with `args` (`mcp add …` / `mcp remove …`),
    /// with the binary Ginka is configured to use for it. Project and local
    /// scopes are a project's, so they run in `workspace`'s worktree and
    /// need one; user scope runs in the home directory. The vendor's own
    /// refusal is the answer when it refuses.
    fn run_vendor_mcp(
        &self,
        provider: &str,
        workspace: Option<&WorkspaceId>,
        scope: ginka_protocol::model::McpScope,
        args: &[String],
    ) -> Result<(), RpcError> {
        let driver = self.driver(provider)?;
        let dir = match (scope, workspace) {
            (ginka_protocol::model::McpScope::User, _) => {
                dirs::home_dir().ok_or_else(|| RpcError::failed("there is no home directory"))?
            }
            (_, Some(workspace)) => self.worktree(workspace)?.path,
            (_, None) => {
                return Err(RpcError::failed(
                    "a project or local MCP server needs the workspace whose project it is for",
                ));
            }
        };
        let mut command = std::process::Command::new(driver.program());
        crate::tool_path::apply(&mut command);
        let output = command
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| {
                RpcError::failed(format!("could not run {}: {error}", driver.program()))
            })?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim();
        let said = if said.is_empty() {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        } else {
            said.to_string()
        };
        Err(RpcError::failed(format!(
            "{} refused: {said}",
            driver.program()
        )))
    }

    /// Give `prompt` to the workspace's latest conversation — queued if it is
    /// working — or, when `agent` names another or there is none, to a new
    /// conversation on that agent. The conversation that did the work knows
    /// why it did it, which is most of fixing what went wrong with it.
    /// Refuse to take away somewhere an agent is working: a removal waits
    /// until every session running in a workspace `affected` picks has
    /// stopped, and says which.
    fn refuse_while_running(
        &self,
        affected: impl Fn(&WorkspaceId) -> bool,
    ) -> Result<(), RpcError> {
        let running: Vec<String> = session::list(&self.conn(), None)
            .map_err(failed)?
            .into_iter()
            .filter(|session| affected(&session.workspace) && self.sessions.is_running(&session.id))
            .map(|session| session.id.0)
            .collect();
        if running.is_empty() {
            return Ok(());
        }
        Err(RpcError::failed(format!(
            "an agent is still running there ({}); stop it first",
            running.join(", ")
        )))
    }

    fn hand_to_agent(
        &mut self,
        workspace: WorkspaceId,
        agent: Option<String>,
        prompt: String,
    ) -> Result<Response, RpcError> {
        let latest = session::latest_for_workspace(&self.conn(), &workspace).map_err(failed)?;
        match latest.filter(|latest| agent.as_ref().is_none_or(|agent| *agent == latest.agent)) {
            Some(latest) => {
                self.handle(Request::QueueMessage {
                    session: latest.id.clone(),
                    text: prompt,
                })?;
                Ok(Response::Session {
                    session: self.session(&latest.id)?,
                })
            }
            None => self.handle(Request::StartSession {
                workspace,
                agent: agent.unwrap_or_else(|| "claude".to_string()),
                prompt,
                model: None,
                reasoning_effort: None,
                service_tier: None,
                account: None,
                access_mode: None,
                origin: None,
            }),
        }
    }

    fn session(&self, id: &SessionId) -> Result<Session, RpcError> {
        session::get(&self.conn(), id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::not_found(format!("no session with id {id}")))
    }

    /// Resolve a driver by id, naming the ones this build has.
    fn driver(&self, agent: &str) -> Result<Arc<dyn AgentDriver>, RpcError> {
        self.drivers.get(agent).ok_or_else(|| {
            RpcError::not_found(format!(
                "no agent named {agent}; available: {}",
                self.drivers.ids().join(", ")
            ))
        })
    }

    /// Every registered project.
    fn projects(&self) -> Result<Vec<Project>, RpcError> {
        project::list_projects(&self.conn()).map_err(failed)
    }

    /// Resolve a project by name, or say what is registered.
    fn project(&self, name: &ProjectName) -> Result<Project, RpcError> {
        self.projects()?
            .into_iter()
            .find(|project| &project.name == name)
            .ok_or_else(|| self.no_such_project(name))
    }

    fn no_such_project(&self, name: &ProjectName) -> RpcError {
        let known: Vec<String> = self
            .projects()
            .unwrap_or_default()
            .into_iter()
            .map(|project| project.name.0)
            .collect();
        if known.is_empty() {
            RpcError::not_found(format!("no project named {name}; none are registered"))
        } else {
            RpcError::not_found(format!(
                "no project named {name}; registered: {}",
                known.join(", ")
            ))
        }
    }

    /// Fire every scheduled job a tick at `now` owes, and say how many were
    /// due — skipped ones included. Prechecks run inline, holding the
    /// service; the daemon uses [`Service::take_due_cron`] and
    /// [`Service::fire_due_cron`] instead so it can let go of it meanwhile.
    pub fn run_due_cron(&mut self, now: chrono::DateTime<chrono::Local>) -> usize {
        let due = self.take_due_cron(now);
        for job in &due {
            let verdict = job.precheck();
            self.fire_due_cron(job, verdict);
        }
        due.len()
    }

    /// The jobs a tick at `now` owes a firing, each with where its precheck
    /// runs. Their clocks move on here, so a job is owed once however long
    /// its precheck takes.
    pub fn take_due_cron(&mut self, now: chrono::DateTime<chrono::Local>) -> Vec<DueCron> {
        let due = match crate::cron::take_due(&self.conn(), &now) {
            Ok(due) => due,
            Err(error) => {
                tracing::error!(%error, "could not read the scheduled jobs");
                return Vec::new();
            }
        };
        due.into_iter()
            .map(|job| {
                let precheck = job.precheck.clone().and_then(|command| {
                    let workspace = job
                        .workspace
                        .clone()
                        .or_else(|| self.project_checkout(&job.project))?;
                    let path = self.worktree(&workspace).ok()?.path;
                    Some((command, path))
                });
                DueCron { job, precheck }
            })
            .collect()
    }

    /// Fire one job [`Service::take_due_cron`] returned, unless its precheck
    /// said not to — in which case the skip is recorded with the reason.
    pub fn fire_due_cron(&mut self, due: &DueCron, verdict: crate::cron::Precheck) {
        match verdict {
            crate::cron::Precheck::Pass => self.fire_cron(&due.job),
            crate::cron::Precheck::Skip(reason) => {
                let _ = crate::cron::record_run(
                    &self.conn(),
                    due.job.id,
                    chrono::Utc::now().timestamp(),
                    ginka_protocol::model::CronOutcome::Skipped,
                    Some(&reason),
                );
            }
        }
    }

    /// Whether the rate table should be fetched again at `now`: never when
    /// the settings say not to, otherwise when there is none or it is a day
    /// old. The fetch itself is the daemon's, outside the service's lock.
    pub fn rates_due(&self, now: i64) -> Option<std::path::PathBuf> {
        if !self.settings.fetch_rates {
            return None;
        }
        let due = self
            .rates
            .as_ref()
            .is_none_or(|rates| rates.is_empty() || rates.is_stale(now));
        due.then(|| self.paths.rates_cache())
    }

    /// The public rate table with the user's own prices over it; `None` when
    /// there is neither.
    fn rates_with_own(&self) -> Option<crate::usage::RateTable> {
        let (prices, aliases) = (&self.settings.model_prices, &self.settings.model_aliases);
        if prices.is_empty() && aliases.is_empty() {
            return self.rates.clone();
        }
        let table = self
            .rates
            .clone()
            .unwrap_or_else(|| crate::usage::RateTable::empty(0));
        Some(table.with_own(prices, aliases))
    }

    /// Bring back the workspaces whose snooze has run out.
    pub fn wake_due(&self, now: i64) {
        let woken = project::wake_due(&self.conn(), now);
        match woken {
            Ok(projects) => {
                for project in projects {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
            }
            Err(error) => tracing::warn!(%error, "could not wake snoozed workspaces"),
        }
    }

    /// Archive the workspaces the user's rules say are done with.
    pub fn archive_due(&self, now: i64) {
        use ginka_protocol::model::PullRequestState;
        let days = i64::from(self.settings.archive_idle_days);
        let idle_since = (days > 0).then(|| now - days * 24 * 60 * 60);
        let closed = if self.settings.archive_closed_pull_requests {
            self.pull_requests
                .iter()
                .filter(|(_, found)| {
                    matches!(
                        found.state,
                        PullRequestState::Merged | PullRequestState::Closed
                    )
                })
                .filter_map(|(workspace, found)| Some((workspace.clone(), found.closed_at?)))
                .collect()
        } else {
            Default::default()
        };
        match project::archive_due(&self.conn(), now, idle_since, &closed) {
            Ok(archived) => {
                let projects: std::collections::BTreeSet<_> = archived
                    .iter()
                    .inspect(|workspace| tracing::info!(%workspace, "archived by rule"))
                    .filter_map(|workspace| Some(workspace.parts()?.0))
                    .collect();
                for project in projects {
                    self.events.emit(DaemonEvent::WorkspacesChanged { project });
                }
            }
            Err(error) => tracing::warn!(%error, "could not archive by rule"),
        }
    }

    /// A message into a workspace put aside, or archived by a rule, brings it
    /// back.
    fn wake_workspace(&self, workspace: &WorkspaceId) {
        let woken = project::wake(&self.conn(), workspace);
        if let (Ok(true), Some((project, _))) = (woken, workspace.parts()) {
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
    }

    /// Use this rate table from now on.
    pub fn set_rates(&mut self, rates: Option<crate::usage::RateTable>) {
        if rates.is_some() {
            self.rates = rates;
        }
    }

    /// [`Service::run_due_cron`] on the daemon host's clock.
    pub fn run_due_cron_now(&mut self) -> usize {
        self.run_due_cron(chrono::Local::now())
    }

    /// Let go of every queue a usage limit held whose window has reset by
    /// `now`, and send the front of each whose session is idle. Answers how
    /// many were resumed.
    pub fn resume_limited_queues(&mut self, now: i64) -> usize {
        let due = self.sessions.resume_due_queues(now);
        for session in &due {
            if let Err(error) = self.dispatch_front(session) {
                tracing::warn!(error = %error.message, %session, "could not resume after the limit");
            }
        }
        due.len()
    }

    /// [`Service::take_due_cron`] on the daemon host's clock.
    pub fn take_due_cron_now(&mut self) -> Vec<DueCron> {
        self.take_due_cron(chrono::Local::now())
    }

    /// Fire one job: skip it while what it last started is still running,
    /// otherwise start its conversation or its terminal, and record the run.
    fn fire_cron(&mut self, job: &ginka_protocol::model::CronJob) {
        use ginka_protocol::model::{CronOutcome, CronVia};
        let now = chrono::Utc::now().timestamp();
        let record = |service: &Self, outcome: CronOutcome, detail: Option<&str>| {
            crate::cron::record_run(&service.conn(), job.id, now, outcome, detail)
        };
        // A reminder goes into its conversation — queued behind a turn that
        // is running, rather than skipped like an overlapping job: what the
        // reader asked to be reminded of still needs saying.
        if let Some(target) = &job.session {
            let sent = self.handle(Request::QueueMessage {
                session: target.clone(),
                text: job.body.clone(),
            });
            let _ = match sent {
                Ok(_) => record(self, CronOutcome::Started, Some(&target.0)),
                Err(error) => record(self, CronOutcome::Failed, Some(&error.message)),
            };
            return;
        }
        let workspace = match &job.workspace {
            Some(workspace) => Some(workspace.clone()),
            None => self.project_checkout(&job.project),
        };
        let Some(workspace) = workspace else {
            let _ = record(
                self,
                CronOutcome::Failed,
                Some(&format!("{} has no checkout to run in", job.project)),
            );
            return;
        };
        let last = crate::cron::last_started(&self.conn(), job.id).unwrap_or_default();
        let still_running = match job.via {
            CronVia::Chat => last
                .session
                .as_ref()
                .is_some_and(|session| self.sessions.is_running(&SessionId(session.clone()))),
            CronVia::Terminal => last.terminal.as_ref().is_some_and(|terminal| {
                self.terminals
                    .list(&workspace)
                    .iter()
                    .any(|open| &open.id.0 == terminal)
            }),
        };
        if still_running {
            let _ = record(
                self,
                CronOutcome::Skipped,
                Some("the previous run is still going"),
            );
            return;
        }

        match job.via {
            CronVia::Chat => {
                let started = self.handle(Request::StartSession {
                    workspace,
                    agent: job.agent.clone().unwrap_or_default(),
                    prompt: job.body.clone(),
                    model: None,
                    reasoning_effort: None,
                    service_tier: None,
                    account: None,
                    access_mode: None,
                    origin: None,
                });
                match started {
                    Ok(Response::Session { session }) => {
                        let _ = record(self, CronOutcome::Started, Some(&session.id.0));
                        let _ = crate::cron::set_last_started(
                            &self.conn(),
                            job.id,
                            &crate::cron::LastStarted {
                                session: Some(session.id.0),
                                terminal: None,
                            },
                        );
                    }
                    Ok(other) => {
                        let _ = record(self, CronOutcome::Failed, Some(&format!("{other:?}")));
                    }
                    Err(error) => {
                        let _ = record(self, CronOutcome::Failed, Some(&error.message));
                    }
                }
            }
            CronVia::Terminal => {
                let Ok(run) = record(self, CronOutcome::Started, None) else {
                    return;
                };
                let path = match self.worktree(&workspace) {
                    Ok(worktree) => worktree.path,
                    Err(error) => {
                        let _ = crate::cron::set_run(
                            &self.conn(),
                            run,
                            CronOutcome::Failed,
                            Some(&error.message),
                        );
                        return;
                    }
                };
                let conn = self.conn.clone();
                let opened = self.terminals.open_command(
                    &workspace,
                    &path,
                    crate::terminal::TerminalCommand {
                        program: std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
                        args: vec!["-lc".into(), job.body.clone()],
                        env: Vec::new(),
                        title: job.name.clone(),
                        on_exit: Some(Box::new(move || {
                            let conn = conn.lock().unwrap_or_else(|e| e.into_inner());
                            let _ =
                                crate::cron::finish_run(&conn, run, chrono::Utc::now().timestamp());
                        })),
                    },
                    24,
                    100,
                );
                match opened {
                    Ok(terminal) => {
                        let _ = crate::cron::set_run(
                            &self.conn(),
                            run,
                            CronOutcome::Started,
                            Some(&terminal.0),
                        );
                        let _ = crate::cron::set_last_started(
                            &self.conn(),
                            job.id,
                            &crate::cron::LastStarted {
                                session: None,
                                terminal: Some(terminal.0),
                            },
                        );
                    }
                    Err(error) => {
                        let _ = crate::cron::set_run(
                            &self.conn(),
                            run,
                            CronOutcome::Failed,
                            Some(&format!("{error:#}")),
                        );
                    }
                }
            }
        }
    }

    /// Similarity search, to be tended off the service's lock.
    pub fn similar(&self) -> Arc<crate::similar::Similar> {
        self.similar.clone()
    }

    /// The repositories whose files similarity search reads: each project's
    /// own checkout, and the other repositories in it. Its worktrees hold the
    /// same files but for what is being changed in them.
    pub fn similar_roots(&self) -> Vec<crate::similar::Root> {
        let projects = self.projects().unwrap_or_default();
        projects
            .iter()
            .filter_map(|project| {
                let checkout = self.project_checkout(&project.name)?;
                let roots = self.checkouts_of(&project.name).ok()?;
                Some(
                    roots
                        .into_iter()
                        .filter(move |(workspace, _)| workspace.workspace() == checkout)
                        .map(|(workspace, path)| crate::similar::Root { workspace, path }),
                )
            })
            .flatten()
            .collect()
    }

    /// The workspace that is the project's own checkout — where a job with no
    /// workspace runs.
    fn project_checkout(&self, name: &ProjectName) -> Option<WorkspaceId> {
        let project = self.project(name).ok()?;
        let worktrees = project::list_worktrees(&self.conn(), name).ok()?;
        worktrees
            .iter()
            .find(|worktree| worktree.path == project.path)
            .or(worktrees.first())
            .map(|worktree| worktree.workspace_id())
    }

    /// Resolve a workspace id to the worktree it names.
    fn worktree(&self, workspace: &WorkspaceId) -> Result<Worktree, RpcError> {
        if let Some(doing) = self.busy.get(workspace) {
            return Err(RpcError::failed(format!("{workspace} is {doing}")));
        }
        let worktree = project::find_worktree(&self.conn(), workspace)
            .map_err(failed)?
            .ok_or_else(|| RpcError::not_found(format!("no workspace named {workspace}")))?;
        if worktree.cleaned_at.is_some() {
            return Err(RpcError::failed(format!(
                "the folder of {workspace} was cleaned up after it was archived; restore the \
                 workspace to work in it"
            )));
        }
        Ok(worktree)
    }

    /// What a Git or file request works in: a workspace's worktree, or, with
    /// an id of [`WorkspaceId::in_repository`], that repository as the
    /// workspace has it, standing in for a worktree. Anything about a
    /// conversation resolves with [`Service::worktree`], which knows no such
    /// id.
    fn checkout_of(&self, workspace: &WorkspaceId) -> Result<Worktree, RpcError> {
        let Some(name) = workspace.repository() else {
            return self.worktree(workspace);
        };
        let worktree = self.worktree(&workspace.workspace())?;
        let repository = self
            .repositories_of(&worktree)?
            .into_iter()
            .find(|known| known.name == name)
            .ok_or_else(|| RpcError::not_found(format!("no repository named {workspace}")))?;
        if !repositories::is_checked_out(&repository.path) {
            return Err(RpcError::failed(format!(
                "{} is not there any more",
                repository.path.display()
            )));
        }
        Ok(Worktree {
            name: format!("{}@{name}", worktree.name),
            branch: git::current_branch(&repository.path).unwrap_or_else(|| "HEAD".into()),
            head: git::head_commit(&repository.path),
            path: repository.path,
            ..worktree
        })
    }

    /// A workspace's repositories beside its project's own.
    fn repositories_of(&self, worktree: &Worktree) -> Result<Vec<Repository>, RpcError> {
        let project = self.project(&worktree.project)?;
        repositories::list(&self.conn(), &project, worktree).map_err(failed)
    }

    /// Every checkout of the project's active workspaces, each repository's
    /// included. A folder several of them work in where it is comes once.
    fn checkouts_of(
        &self,
        project: &ProjectName,
    ) -> Result<Vec<(WorkspaceId, std::path::PathBuf)>, RpcError> {
        let project = self.project(project)?;
        let worktrees = project::list_worktrees(&self.conn(), &project.name).map_err(failed)?;
        let mut found: Vec<(WorkspaceId, std::path::PathBuf)> = Vec::new();
        for worktree in worktrees.into_iter().filter(|worktree| !worktree.archived) {
            let id = worktree.workspace_id();
            let others = repositories::list(&self.conn(), &project, &worktree).map_err(failed)?;
            found.push((id.clone(), worktree.path));
            for other in others {
                if repositories::is_checked_out(&other.path)
                    && !found.iter().any(|(_, path)| *path == other.path)
                {
                    found.push((id.in_repository(&other.name), other.path));
                }
            }
        }
        Ok(found)
    }

    /// The checkout that what [`Service::checkout_of`] answered is a worktree
    /// of, which is where its branch is merged.
    fn root_of(&self, worktree: &Worktree) -> Result<std::path::PathBuf, RpcError> {
        let id = worktree.workspace_id();
        let Some(name) = id.repository() else {
            return Ok(self.project(&worktree.project)?.path);
        };
        let workspace = self.worktree(&id.workspace())?;
        self.repositories_of(&workspace)?
            .into_iter()
            .find(|known| known.name == name)
            .map(|known| known.folder)
            .ok_or_else(|| RpcError::not_found(format!("no repository named {id}")))
    }

    /// The branch work in that checkout is compared with and merged into.
    fn default_branch_of(&self, worktree: &Worktree) -> Result<String, RpcError> {
        if worktree.workspace_id().repository().is_none() {
            return Ok(self.project(&worktree.project)?.default_branch);
        }
        Ok(git::default_branch(&self.root_of(worktree)?))
    }

    /// The workspace whose worktree holds `path` — the innermost one, since
    /// a scratch or nested worktree can sit inside another's directory.
    ///
    /// Compared both as given and canonicalized, because an agent's working
    /// directory may name the worktree through a symlink (`/tmp` on macOS).
    fn workspace_holding(&self, path: &std::path::Path) -> Result<WorkspaceId, RpcError> {
        let canonical = std::fs::canonicalize(path).ok();
        let conn = self.conn();
        let mut best: Option<(usize, WorkspaceId)> = None;
        for project in project::list_projects(&conn).map_err(failed)? {
            for worktree in project::list_worktrees(&conn, &project.name).map_err(failed)? {
                let id = worktree.workspace_id();
                let own = repositories::own(&conn, &worktree).map_err(failed)?;
                let roots = std::iter::once(worktree.path).chain(own.into_iter().map(|o| o.path));
                for given in roots {
                    let root = std::fs::canonicalize(&given).unwrap_or(given.clone());
                    let inside = path.starts_with(&given)
                        || canonical
                            .as_ref()
                            .is_some_and(|path| path.starts_with(&root));
                    let depth = root.components().count();
                    if inside && best.as_ref().is_none_or(|(deepest, _)| depth > *deepest) {
                        best = Some((depth, id.clone()));
                    }
                }
            }
        }
        best.map(|(_, workspace)| workspace)
            .ok_or_else(|| RpcError::not_found(format!("no workspace holds {}", path.display())))
    }

    /// Everything the dashboard draws for one workspace.
    ///
    /// Status is read from git on demand rather than from a cache: a stale
    /// dirty flag is worse than a subprocess, and the poller that will keep
    /// this warm lands with the status tick in M1. A worktree whose directory
    /// has been deleted under us reports a default status rather than failing
    /// the whole listing.
    fn summarize(&self, worktree: Worktree) -> WorkspaceSummary {
        let others = self.repositories_of(&worktree).unwrap_or_default();
        let layer = stack::of(&self.conn(), &worktree).unwrap_or_default();
        let state = GitState::read(&worktree, others, layer, &HashMap::new());
        self.summarize_with(worktree, state)
    }

    /// A workspace's summary from what git said about it, read beforehand
    /// and possibly without the service held.
    fn summarize_with(&self, worktree: Worktree, state: GitState) -> WorkspaceSummary {
        let GitState {
            status,
            last_commit_at,
            indexed,
            repositories,
            stacked_on,
        } = state;
        let session = session::latest_for_workspace(&self.conn(), &worktree.workspace_id())
            .unwrap_or_default();
        let queued = session
            .as_ref()
            .map(|session| self.sessions.queued_count(&session.id))
            .unwrap_or(0);
        let id = worktree.workspace_id();
        // Bound first: a guard in the literal below is held to its end, and
        // a second one there would wait on it forever.
        let (status_note, pull_request_watch) = {
            let conn = self.conn();
            (
                project::status_note(&conn, &id).unwrap_or_default(),
                crate::pr_watch::shown(&conn, &id).unwrap_or_default(),
            )
        };
        let stacked_on = stacked_on.map(|(branch, behind)| {
            let workspace = self.holder_of(&worktree.project, &branch);
            ginka_protocol::model::StackedOn {
                merged: workspace.as_ref().is_some_and(|id| self.is_merged(id)),
                workspace,
                branch,
                behind,
            }
        });
        WorkspaceSummary {
            stacked_on,
            indexed,
            worktree,
            status,
            session,
            last_commit_at,
            queued,
            pull_request: self.pull_requests.get(&id).cloned(),
            status_note,
            pull_request_watch,
            repositories: repositories
                .into_iter()
                .map(|(repository, branch, status)| {
                    let id = id.in_repository(&repository.name);
                    WorkspaceRepository {
                        pull_request: self.pull_requests.get(&id).cloned(),
                        id,
                        name: repository.name,
                        path: repository.path,
                        branch,
                        own: repository.own,
                        status,
                    }
                })
                .collect(),
        }
    }
}

/// Say which repository a prompt is about, when it is not the one the agent
/// runs in: the paths in it are relative to that one.
fn in_checkout(worktree: &Worktree, prompt: String) -> String {
    match worktree.workspace_id().repository() {
        None => prompt,
        Some(_) => format!(
            "This is about the repository at {}; the paths below are relative to it.\n\n{prompt}",
            worktree.path.display()
        ),
    }
}

/// Snapshot every part of a checkpoint as it is now, before it is changed.
/// What was taken comes back also when one could not be.
fn keep_parts(
    parts: &[(Checkpoint, std::path::PathBuf)],
    why: &str,
) -> (Vec<Checkpoint>, Result<()>) {
    let (mut kept, at) = (Vec::new(), now());
    for (part, path) in parts {
        let taken = checkpoint::snapshot(
            path,
            checkpoint::TurnRef {
                workspace: &part.workspace,
                session: &part.session,
                turn: part.turn,
            },
            &format!("{why}: {}", part.label),
            at,
        );
        match taken {
            Ok(taken) => kept.push(taken),
            Err(error) => return (kept, Err(error)),
        }
    }
    (kept, Ok(()))
}

/// Store what [`keep_parts`] took, as one checkpoint.
fn store_parts(conn: &Connection, kept: &[Checkpoint]) -> Result<()> {
    for part in kept {
        checkpoint::insert(conn, part)?;
        if part.id != kept[0].id {
            checkpoint::join(conn, part, &kept[0])?;
        }
    }
    Ok(())
}

/// Do something in one repository after the other, and say which were done
/// already when one fails.
fn each_repository<T>(
    places: &[(std::path::PathBuf, T)],
    act: impl Fn(&std::path::Path, &T) -> Result<()>,
) -> Result<()> {
    for (index, (path, what)) in places.iter().enumerate() {
        act(path, what).with_context(|| {
            let done: Vec<_> = places[..index]
                .iter()
                .map(|(path, _)| path.display().to_string())
                .collect();
            if done.is_empty() {
                format!("in {}", path.display())
            } else {
                format!(
                    "stopped at {}, after {}; a checkpoint holds what was there",
                    path.display(),
                    done.join(", ")
                )
            }
        })?;
    }
    Ok(())
}

/// What a branch's own work is told from.
enum Base {
    /// Where it left this branch.
    Branch(String),
    /// Where its stack was under it.
    Layer(stack::Layer),
}

impl Base {
    /// The branch's name.
    fn branch(&self) -> &str {
        match self {
            Self::Branch(branch) => branch,
            Self::Layer(layer) => &layer.parent,
        }
    }

    /// The commit the work in `path` starts from.
    fn fork(&self, path: &std::path::Path) -> Result<String> {
        match self {
            Self::Branch(branch) => git::fork_point(path, branch),
            Self::Layer(layer) => stack::start(path, layer, None),
        }
    }
}

/// Which revisions a diff compares.
enum DiffPlan {
    /// The worktree against a commit.
    Since(String),
    /// Two snapshots: a turn's start and end.
    Between(String, String),
    /// The worktree against where it forked from this branch.
    ForkOf(Base),
    /// The worktree's own staged, unstaged or uncommitted changes.
    Worktree(ChangeSource),
}

/// A turn whose added lines may be in a worktree diff.
struct Turn {
    created_at: i64,
    start: String,
    end: String,
    /// Already in the service's [`crate::attribution::TurnLinesCache`].
    known: bool,
}

/// A diff to read, resolved under the lock ([`Service::plan_changes`]).
struct ChangesPlan {
    path: std::path::PathBuf,
    source: ChangeSource,
    context_lines: u8,
    diff: DiffPlan,
    /// For a worktree diff, the turns to attribute its lines to.
    turns: Option<Vec<Turn>>,
}

/// A diff read off the lock, and the turns read for it.
struct ChangesRead {
    source: ChangeSource,
    files: Result<Vec<ginka_protocol::model::FileChange>>,
    /// The turns to attribute with, and what was read of those not cached.
    turns: Vec<(String, String)>,
    fresh: Vec<(String, String, crate::attribution::TurnLines)>,
    path: std::path::PathBuf,
}

impl ChangesPlan {
    /// Read the diff, and the lines any turn not read before added. Only
    /// turns since the last commit count — an older turn's lines are in the
    /// commit, not the diff — and at most the newest [`ATTRIBUTION_TURNS`].
    fn read(self) -> ChangesRead {
        let path = &self.path;
        let files = match &self.diff {
            DiffPlan::Since(commit) => {
                git::changes_since_with_context(path, commit, self.context_lines)
            }
            DiffPlan::Between(start, end) => {
                git::changes_between_with_context(path, start, end, self.context_lines)
            }
            DiffPlan::ForkOf(base) => base
                .fork(path)
                .and_then(|fork| git::changes_since_with_context(path, &fork, self.context_lines)),
            DiffPlan::Worktree(source) => {
                git::changes_with_context(path, source, self.context_lines)
            }
        };
        let mut turns = Vec::new();
        let mut fresh = Vec::new();
        if let (Ok(_), Some(candidates)) = (&files, self.turns) {
            let since = git::last_commit_time(path).unwrap_or(i64::MIN);
            for turn in candidates
                .into_iter()
                .filter(|turn| turn.created_at >= since)
                .take(ATTRIBUTION_TURNS)
            {
                if !turn.known {
                    match crate::attribution::turn_lines(path, &turn.start, &turn.end) {
                        Ok(lines) => fresh.push((turn.start.clone(), turn.end.clone(), lines)),
                        // Failing to work it out leaves the lines unmarked
                        // rather than failing the diff.
                        Err(error) => {
                            tracing::debug!(%error, "could not attribute the diff's lines");
                            turns.clear();
                            fresh.clear();
                            break;
                        }
                    }
                }
                turns.push((turn.start, turn.end));
            }
        }
        ChangesRead {
            source: self.source,
            files,
            turns,
            fresh,
            path: self.path,
        }
    }
}

impl ChangesRead {
    /// Keep what was read of new turns and mark the diff's lines.
    fn finish(self, service: &mut Service) -> Result<Response, RpcError> {
        let mut files = self.files.map_err(failed)?;
        for (start, end, lines) in self.fresh {
            service.turn_lines.keep(start, end, lines);
        }
        if !self.turns.is_empty() {
            // Everything is cached by now; a read here is only the rare turn
            // the cache let go of in between.
            let path = self.path;
            let read = |start: &str, end: &str| crate::attribution::turn_lines(&path, start, end);
            match service.turn_lines.added_lines(&self.turns, read) {
                Ok(by_agent) => crate::attribution::mark(&mut files, &by_agent),
                Err(error) => tracing::debug!(%error, "could not attribute the diff's lines"),
            }
        }
        Ok(Response::Changes {
            changes: Changes {
                source: self.source,
                files,
            },
        })
    }
}

/// What a workspace summary needs from the worktree itself: everything that
/// takes a subprocess or a disk read, so it can be read off the lock.
struct GitState {
    status: ginka_protocol::model::BranchStatus,
    last_commit_at: Option<i64>,
    indexed: bool,
    /// The other repositories, each with its live branch and status.
    repositories: Vec<(Repository, String, ginka_protocol::model::BranchStatus)>,
    /// The branch this one is stacked on, and whether that has moved on.
    stacked_on: Option<(String, bool)>,
}

/// The branch a repository is on and how it stands.
fn branch_and_status(path: &std::path::Path) -> (String, ginka_protocol::model::BranchStatus) {
    let branch = git::current_branch(path).unwrap_or_else(|| "HEAD".into());
    (branch, git::branch_status(path).unwrap_or_default())
}

impl GitState {
    /// `shared` is what was read already of folders several workspaces work in.
    fn read(
        worktree: &Worktree,
        others: Vec<Repository>,
        layer: Option<stack::Layer>,
        shared: &HashMap<std::path::PathBuf, (String, ginka_protocol::model::BranchStatus)>,
    ) -> Self {
        if worktree.cleaned_at.is_some() {
            return Self {
                status: Default::default(),
                last_commit_at: None,
                indexed: false,
                repositories: Vec::new(),
                stacked_on: layer.map(|layer| (layer.parent, false)),
            };
        }
        let repositories = others
            .into_iter()
            .map(|repository| {
                let known = shared.get(&repository.path).cloned();
                let (branch, status) = known.unwrap_or_else(|| branch_and_status(&repository.path));
                (repository, branch, status)
            })
            .collect();
        let worktree = worktree.path.as_path();
        Self {
            status: git::branch_status(worktree).unwrap_or_default(),
            last_commit_at: git::last_commit_time(worktree),
            indexed: crate::tools::is_indexed(worktree),
            repositories,
            stacked_on: layer.map(|layer| {
                let behind = stack::is_behind(worktree, &layer);
                (layer.parent, behind)
            }),
        }
    }
}

/// How many recent turns line attribution reads at most.
const ATTRIBUTION_TURNS: usize = 20;

/// A scheduled job a tick owes a firing, and the probe to run before it.
#[derive(Debug, Clone)]
pub struct DueCron {
    /// The job, as stored when the tick took it.
    pub job: ginka_protocol::model::CronJob,
    /// Its precheck command and the checkout it runs in; `None` when the job
    /// has none, or has nowhere to run — which firing then reports.
    pub precheck: Option<(String, std::path::PathBuf)>,
}

impl DueCron {
    /// Run the precheck, if there is one. Blocks for up to
    /// [`crate::cron::PRECHECK_TIMEOUT`]; call it without the service held.
    pub fn precheck(&self) -> crate::cron::Precheck {
        match &self.precheck {
            Some((command, dir)) => {
                crate::cron::run_precheck(command, dir, crate::cron::PRECHECK_TIMEOUT)
            }
            None => crate::cron::Precheck::Pass,
        }
    }
}

/// One project's worth of work for the pull request poller.
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestPlan {
    /// Where `gh` runs.
    pub root: std::path::PathBuf,
    /// Every workspace in the project and the branch it is on now.
    pub branches: Vec<(WorkspaceId, String)>,
}

/// What another session's message looks like to the one receiving it: who
/// sent it, and the tool that answers it, above the words themselves.
pub fn framed_message(sender: &Session, text: &str) -> String {
    let title = sender.title.as_deref().unwrap_or("untitled");
    format!(
        "[Message from Ginka session {id} ({agent}, \"{title}\") in workspace {workspace}. \
         To reply, call ginka_session_send with session \"{id}\".]\n\n{text}",
        id = sender.id,
        agent = sender.agent,
        workspace = sender.workspace,
    )
}

/// A conversation's title, from the prompt that opened it.
///
/// The first line, because a prompt's first line is its subject and the rest
/// is detail; bounded, because a title is read in a list.
fn title_from(prompt: &str) -> String {
    let first = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first.chars().count() <= 72 {
        return first.to_string();
    }
    let kept: String = first.chars().take(71).collect();
    format!("{kept}…")
}

/// Unix seconds.
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Today's date, for the scratch directory a user reads.
///
/// Local rather than UTC: the directory is a human's filing, and work done at
/// 23:00 belongs under the day they did it on.
fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

impl Service {
    /// Ask the same question in one worktree per attempt.
    ///
    /// Each arm goes the way a hand-made workspace does — [`check_out`] off
    /// the lock, [`Service::adopt_worktree`] and `StartSession` on it — so it
    /// gets the project's setup and its own checkpoint the same way. An arm that fails is reported and the rest carry on:
    /// two answers are worth having even when the third never started.
    fn fan_out(
        &mut self,
        project: ProjectName,
        prefix: &str,
        base: Option<String>,
        prompt: String,
        attempts: Vec<ginka_protocol::rpc::Attempt>,
    ) -> Step {
        if attempts.is_empty() {
            return Step::Done(Err(RpcError::failed(
                "a fan-out needs at least one attempt",
            )));
        }
        let project = match self.project(&project) {
            Ok(project) => project,
            Err(error) => return Step::Done(Err(error)),
        };
        if project.kind == ProjectKind::Plain {
            return Step::Done(Err(RpcError::failed(format!(
                "{} is a plain folder and has no worktrees",
                project.name
            ))));
        }
        let planned: Vec<(String, std::path::PathBuf, ginka_protocol::rpc::Attempt)> = attempts
            .into_iter()
            .enumerate()
            .map(|(index, attempt)| {
                let branch = format!("{prefix}-{}", index + 1);
                let path = self
                    .paths
                    .worktrees()
                    .join(&project.name.0)
                    .join(slugify(&branch));
                (branch, path, attempt)
            })
            .collect();
        for (branch, path, _) in &planned {
            match self.reclaim(&project, path, branch) {
                Ok(None) => {}
                Ok(Some(worktree)) => {
                    return Step::Done(Err(RpcError::failed(format!(
                        "{branch} belongs to {}, whose folder was cleaned up; choose another \
                         name",
                        worktree.workspace_id()
                    ))));
                }
                Err(error) => return Step::Done(Err(error)),
            }
        }
        Step::Away(Box::new(move || {
            // The checkouts, without the service held; the sessions after,
            // with it.
            let checked_out: Vec<_> = planned
                .into_iter()
                .map(|(branch, path, attempt)| {
                    let outcome =
                        repositories::check_out_all(&project, &path, &branch, base.as_deref());
                    (branch, outcome, attempt)
                })
                .collect();
            Box::new(move |service: &mut Service| {
                let mut started = Vec::new();
                let mut failed = Vec::new();
                for (branch, outcome, attempt) in checked_out {
                    let workspace =
                        match outcome
                            .map_err(|error| format!("{error:#}"))
                            .and_then(|made| {
                                service
                                    .adopt_worktree(&project, &made, &branch)
                                    .map_err(|error| error.message)
                            }) {
                            Ok(Response::Workspace { workspace }) => workspace,
                            Ok(other) => {
                                failed.push(format!("{branch}: unexpected answer {other:?}"));
                                continue;
                            }
                            Err(error) => {
                                failed.push(format!("{branch}: {error}"));
                                continue;
                            }
                        };
                    match service.handle(Request::StartSession {
                        workspace: workspace.worktree.workspace_id(),
                        agent: attempt.agent.clone(),
                        prompt: prompt.clone(),
                        model: attempt.model.clone(),
                        reasoning_effort: None,
                        service_tier: None,
                        account: attempt.account.clone(),
                        access_mode: None,
                        origin: None,
                    }) {
                        Ok(Response::Session { session }) => started.push(session),
                        Ok(other) => failed.push(format!("{branch}: unexpected answer {other:?}")),
                        Err(error) => failed.push(format!("{branch}: {}", error.message)),
                    }
                }
                Ok(Response::FannedOut { started, failed })
            })
        }))
    }

    /// Stop every agent turn and close every terminal, and say how many
    /// agents were running.
    ///
    /// Agents run in process groups of their own, so nothing else ends them
    /// when the daemon exits; left behind they keep editing worktrees and
    /// spending tokens with nobody watching. The daemon calls this on its way
    /// out.
    pub fn stop_everything(&mut self) -> usize {
        self.terminals.close_all();
        self.sessions.cancel_all()
    }

    /// Reconcile every project's worktrees against git.
    ///
    /// The daemon's own tick rather than each client's: a worktree added with
    /// the user's own git, or removed by hand, is something every window
    /// should learn about, and having each of them poll for it is the same
    /// work done once per window.
    pub fn sync(&mut self) {
        let Ok(projects) = self.projects() else {
            return;
        };
        for project in projects {
            let report = {
                let conn = self.conn();
                registry::sync_worktrees(&conn, &project)
            };
            match report {
                Ok(report) if !report.is_empty() => {
                    tracing::debug!(project = project.name.0, "worktrees reconciled");
                    self.events.emit(DaemonEvent::WorkspacesChanged {
                        project: project.name.clone(),
                    });
                }
                Err(error) => {
                    tracing::debug!(%error, project = project.name.0, "could not reconcile")
                }
                _ => {}
            }
        }
    }

    /// Re-read every workspace's git status, and push what changed.
    ///
    /// Only the difference: a status that is the same as last tick is not news,
    /// and a push per workspace per minute would be a push that clients learn
    /// to ignore.
    pub fn poll_statuses(&mut self) {
        let worktrees = self.status_plan();
        let read = read_statuses(worktrees);
        self.take_statuses(read);
    }

    /// The worktrees whose status the poller reads.
    fn status_plan(&self) -> Vec<(WorkspaceId, std::path::PathBuf)> {
        let Ok(projects) = self.projects() else {
            return Vec::new();
        };
        projects
            .iter()
            .filter_map(|project| project::list_worktrees(&self.conn(), &project.name).ok())
            .flatten()
            .filter(|worktree| worktree.cleaned_at.is_none())
            .flat_map(|worktree| {
                let id = worktree.workspace_id();
                let own = repositories::own(&self.conn(), &worktree).unwrap_or_default();
                let others: Vec<_> = own
                    .into_iter()
                    .map(|known| (id.in_repository(&known.name), known.path))
                    .collect();
                std::iter::once((id, worktree.path)).chain(others)
            })
            .collect()
    }

    /// Keep the statuses read, announcing the ones that changed.
    fn take_statuses(
        &mut self,
        read: Vec<(WorkspaceId, Option<ginka_protocol::model::BranchStatus>)>,
    ) {
        let mut seen = std::collections::HashSet::new();
        for (id, status) in read {
            seen.insert(id.clone());
            let Some(status) = status else {
                continue;
            };
            if self.statuses.get(&id) == Some(&status) {
                continue;
            }
            self.statuses.insert(id.clone(), status);
            self.events.emit(DaemonEvent::WorkspaceStatusChanged {
                workspace: id,
                status,
            });
        }
        // A workspace that is gone is not worth remembering the status of.
        self.statuses.retain(|id, _| seen.contains(id));
    }

    /// The projects whose pull requests the poller should read: each one's
    /// root and the branch every workspace in it is on, then the same of the
    /// other repositories workspaces have worktrees of.
    ///
    /// A plain folder has nothing to ask GitHub about. Whether a repository
    /// has a remote is the poller's to look up, outside the service's lock.
    pub fn pull_request_plan(&self) -> Vec<PullRequestPlan> {
        let Ok(projects) = self.projects() else {
            return Vec::new();
        };
        projects
            .into_iter()
            .filter(|project| project.kind == ginka_protocol::ProjectKind::Git)
            .filter_map(|project| {
                let worktrees = project::list_worktrees(&self.conn(), &project.name).ok()?;
                let branches = worktrees
                    .iter()
                    .map(|worktree| (worktree.workspace_id(), worktree.branch.clone()))
                    .collect();
                let mut plans = vec![PullRequestPlan {
                    root: project.path,
                    branches,
                }];
                for worktree in worktrees.iter().filter(|known| known.cleaned_at.is_none()) {
                    let id = worktree.workspace_id();
                    let own = repositories::own(&self.conn(), worktree).unwrap_or_default();
                    for known in own {
                        let Some(branch) = git::current_branch(&known.path) else {
                            continue;
                        };
                        let branch = (id.in_repository(&known.name), branch);
                        match plans.iter_mut().find(|plan| plan.root == known.folder) {
                            Some(plan) => plan.branches.push(branch),
                            None => plans.push(PullRequestPlan {
                                root: known.folder,
                                branches: vec![branch],
                            }),
                        }
                    }
                }
                Some(plans)
            })
            .flatten()
            .collect()
    }

    /// Keep what a read of one project's pull requests found for each of its
    /// workspaces, and push what changed.
    pub fn set_pull_requests(
        &mut self,
        found: Vec<(WorkspaceId, Option<ginka_protocol::model::PullRequest>)>,
    ) {
        for (workspace, pull_request) in found {
            self.note_pull_request(workspace, pull_request);
        }
    }

    /// Remember one workspace's pull request, telling clients only when it is
    /// news.
    fn note_pull_request(
        &mut self,
        workspace: WorkspaceId,
        pull_request: Option<ginka_protocol::model::PullRequest>,
    ) {
        if self.pull_requests.get(&workspace) == pull_request.as_ref() {
            return;
        }
        let was_merged = self.is_merged(&workspace);
        match &pull_request {
            Some(known) => self.pull_requests.insert(workspace.clone(), known.clone()),
            None => self.pull_requests.remove(&workspace),
        };
        // What is stacked on it says so too, and is told apart by it.
        if was_merged != self.is_merged(&workspace)
            && let Some((project, _)) = workspace.parts()
            && self
                .layers_of(&project)
                .is_ok_and(|layers| !layers.is_empty())
        {
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
        self.events.emit(DaemonEvent::WorkspacePullRequestChanged {
            workspace,
            pull_request,
        });
    }

    /// Do what the project asked for in a new worktree.
    ///
    /// A fresh checkout has none of the files the repository deliberately does
    /// not track, and an agent started there fails on its first command for a
    /// reason that has nothing to do with its task. What went wrong is logged
    /// rather than returned: the worktree exists by now, and removing it
    /// because an install failed would throw away the branch the user asked
    /// for. Commands the user has not allowed, and a file that cannot be read,
    /// leave the workspace waiting for an answer.
    fn set_up(
        &self,
        folder: &std::path::Path,
        path: &std::path::Path,
        worktree: &Worktree,
    ) -> Result<(), RpcError> {
        let setup = match crate::setup::read(folder) {
            Ok(setup) => setup,
            Err(error) => {
                tracing::warn!(%error, "a project's setup file could not be read");
                return setup_trust::wait(&self.conn(), worktree, folder).map_err(failed);
            }
        };
        // The files first, before anything can start in the worktree.
        self.copy_setup_files(folder, path, &setup);
        if setup_trust::allows(&self.conn(), folder, &setup.commands).map_err(failed)? {
            self.run_setup(path, &setup.commands, &worktree.workspace_id());
            Ok(())
        } else {
            setup_trust::wait(&self.conn(), worktree, folder).map_err(failed)
        }
    }

    /// Bring across the untracked files a repository's setup names.
    fn copy_setup_files(
        &self,
        folder: &std::path::Path,
        path: &std::path::Path,
        setup: &crate::setup::Setup,
    ) {
        let copying = crate::setup::Setup {
            copy: setup.copy.clone(),
            commands: Vec::new(),
        };
        for problem in crate::setup::run(folder, path, &copying).problems {
            tracing::warn!(problem, worktree = %path.display(), "setting up the worktree");
        }
    }

    /// Run setup commands in a terminal of the workspace's own, as Orca runs
    /// its setup script: an install is minutes, and the reader should see it
    /// happen rather than wait on a request that says nothing.
    fn run_setup(&self, path: &std::path::Path, commands: &[String], workspace: &WorkspaceId) {
        if commands.is_empty() {
            return;
        }
        let command = crate::terminal::TerminalCommand {
            program: "sh".to_string(),
            args: crate::setup::terminal_args(commands),
            env: Vec::new(),
            title: "setup".to_string(),
            on_exit: None,
        };
        if let Err(error) = self
            .terminals
            .open_command(workspace, path, command, 24, 100)
        {
            tracing::warn!(%error, "could not start the project's setup");
        }
    }

    /// The folders of a project that new worktrees are made of.
    fn setup_folders(&self, project: &Project) -> Vec<std::path::PathBuf> {
        if project.kind != ginka_protocol::model::ProjectKind::Git {
            return Vec::new();
        }
        std::iter::once(&project.path)
            .chain(&project.folders)
            .filter(|folder| repositories::is_root(folder))
            .cloned()
            .collect()
    }

    /// Refuse a folder that is not one of the project's repositories.
    fn setup_folder(
        &self,
        project: &ProjectName,
        folder: &std::path::Path,
    ) -> Result<(), RpcError> {
        let project = self.project(project)?;
        if self
            .setup_folders(&project)
            .iter()
            .any(|known| known == folder)
        {
            return Ok(());
        }
        Err(RpcError::not_found(format!(
            "{} is not a repository of {}",
            folder.display(),
            project.name
        )))
    }

    fn project_setup(&self, project: &ProjectName) -> Result<Response, RpcError> {
        let project = self.project(project)?;
        let conn = self.conn();
        let setups = self
            .setup_folders(&project)
            .iter()
            .map(|folder| setup_trust::describe(&conn, &project.name, folder))
            .collect::<anyhow::Result<_>>()
            .map_err(failed)?;
        Ok(Response::ProjectSetup { setups })
    }

    /// Let `folder`'s commands run, and run them where they are waited for.
    fn allow_setup(
        &mut self,
        folder: &std::path::Path,
        commands: &[String],
    ) -> Result<(), RpcError> {
        setup_trust::allow(&self.conn(), folder, commands).map_err(failed)?;
        let waiting = setup_trust::take_waiting(&self.conn(), folder).map_err(failed)?;
        let setup =
            crate::setup::read(folder).map_err(|error| RpcError::failed(format!("{error:#}")))?;
        for (project, name) in waiting {
            let workspace = WorkspaceId::new(&project, &name);
            let Ok(worktree) = self.worktree(&workspace) else {
                continue;
            };
            let path = if self.project(&project)?.path == folder {
                worktree.path.clone()
            } else {
                match repositories::own(&self.conn(), &worktree)
                    .map_err(failed)?
                    .into_iter()
                    .find(|known| known.folder == folder)
                {
                    Some(known) => known.path,
                    None => continue,
                }
            };
            // An archived workspace's worktree may have been cleaned up.
            if path.is_dir() {
                self.run_setup(&path, &setup.commands, &workspace);
            }
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
        Ok(())
    }
}

/// The lines that say something, without the space around them.
fn filled(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// Turn a domain failure into the protocol's generic failure.
/// What an account runs on: its provider's driver, and the environment that
/// points that driver's CLI at the account's directory.
type AccountRuntime = (Arc<dyn AgentDriver>, Vec<(String, String)>);

/// An account error as a client sees it: a name that is not there is a
/// not-found, and the rest are refusals with the reason in them.
fn account_error(error: crate::account::AccountError) -> RpcError {
    match error {
        crate::account::AccountError::Unknown(_) => RpcError::not_found(error.to_string()),
        other => RpcError::failed(other.to_string()),
    }
}

/// [`failed`] with everything that led to it.
fn failed_because(error: anyhow::Error) -> RpcError {
    RpcError::failed(format!("{error:#}"))
}

fn failed(error: impl std::fmt::Display) -> RpcError {
    RpcError::failed(error.to_string())
}

/// Replace every value in an `env` or `headers` map with `[set]`, and what
/// could be a key in a `url` with `…`: which variables an agent is given is
/// the reader's to see; what they hold — keys, tokens — is not for the wire
/// (`docs/accounts.md` §10).
fn redact_secrets(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                match field {
                    serde_json::Value::Object(secrets) if key == "env" || key == "headers" => {
                        for secret in secrets.values_mut() {
                            *secret = serde_json::Value::String("[set]".into());
                        }
                    }
                    serde_json::Value::String(url) if key == "url" => {
                        *url = crate::mcp_inventory::redact(url);
                    }
                    other => redact_secrets(other),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(redact_secrets),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_with_no_clients_still_answers() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("state"));
        let mut service = Service::open(paths, Arc::new(NullSink)).unwrap();
        assert_eq!(service.handle(Request::Ping).unwrap(), Response::Ack);
    }

    #[test]
    fn a_conversation_is_titled_by_what_was_asked_of_it() {
        assert_eq!(
            title_from("Fix the parser\n\nIt drops the last token."),
            "Fix the parser",
            "the first line is the subject; the rest is detail"
        );
        assert_eq!(title_from("   \n  spaced  \n"), "spaced");
        assert_eq!(title_from(""), "");
        let long = title_from(&"x".repeat(200));
        assert_eq!(long.chars().count(), 72, "a title is read in a list");
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_request_naming_a_workspace_that_is_not_there_is_not_found() {
        // Every method in the protocol is implemented, so the interesting
        // failure is a bad argument rather than a missing capability.
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("state"));
        let mut service = Service::open(paths, Arc::new(NullSink)).unwrap();
        let error = service
            .handle(Request::ListCheckpoints {
                workspace: WorkspaceId("comet/harbor".into()),
            })
            .unwrap_err();
        assert_eq!(error.code, "not_found");
    }

    #[test]
    fn asking_about_a_session_that_does_not_exist_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("state"));
        let mut service = Service::open(paths, Arc::new(NullSink)).unwrap();
        let error = service
            .handle(Request::CancelSession {
                session: SessionId("absent".into()),
            })
            .unwrap_err();
        assert_eq!(error.code, "not_found");
    }
}
