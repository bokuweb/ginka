//! Running an agent, end to end, against the fake agent binary.
//!
//! Nothing here talks to a vendor: the scripted stand-in speaks Claude Code's
//! `stream-json`, so the real driver parses it and only the process on the far
//! end is fake. That is what makes supervision, cancellation, queued follow-ups
//! and resume testable without a network or a token budget.

mod support;

use ginka_core::driver::{
    AgentDriver, CommandSpec, CompactionSpec, ParseState, Registry, SessionSpec,
    claude::ClaudeDriver, codex::CodexDriver,
};
use ginka_core::service::{EventSink, Service};
use ginka_core::{Paths, db};
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{SessionState, TranscriptEntry, TranscriptPayload};
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{AgentEvent, ProjectName, SessionId, WorkspaceId};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The scripted agent this test run built.
const FAKE_AGENT: &str = env!("CARGO_BIN_EXE_ginka-fake-agent");

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<DaemonEvent>>,
}

impl Recorder {
    fn all(&self) -> Vec<DaemonEvent> {
        self.events.lock().unwrap().clone()
    }
}

impl EventSink for Recorder {
    fn emit(&self, event: DaemonEvent) {
        self.events.lock().unwrap().push(event);
    }
}

/// Codex's test transport with the opposite N2 answer, so the replacement
/// path is exercised without a live provider.
struct RestartDriver {
    inner: CodexDriver,
}

/// A scripted transport that can pause on a normalized question and accepts
/// the answer on the same input stream. The shipped CLI transports do not
/// expose this yet; this pins the daemon contract without a live vendor.
struct ResponseDriver {
    inner: ClaudeDriver,
}

impl ResponseDriver {
    fn new(program: &str, script: &std::path::Path) -> Self {
        Self {
            inner: ClaudeDriver::with_program(program)
                .with_env("GINKA_FAKE_AGENT_SCRIPT", script.to_string_lossy()),
        }
    }
}

impl AgentDriver for ResponseDriver {
    fn id(&self) -> &'static str {
        "response-agent"
    }

    fn display_name(&self) -> &'static str {
        "Response agent"
    }

    fn models(&self) -> Vec<ginka_protocol::ProviderModel> {
        self.inner.models()
    }

    fn compaction(&self, spec: &SessionSpec, vendor_session_id: &str) -> Option<CompactionSpec> {
        let mut compact = spec.clone();
        compact.prompt = "/compact".into();
        Some(CompactionSpec {
            command: self.inner.resume_command(&compact, vendor_session_id),
            input: Vec::new(),
        })
    }

    fn program(&self) -> &str {
        self.inner.program()
    }

    fn probe_command(&self) -> CommandSpec {
        self.inner.probe_command()
    }

    fn parse_version(&self, output: &str) -> Option<String> {
        self.inner.parse_version(output)
    }

    fn start_command(&self, spec: &SessionSpec) -> CommandSpec {
        self.inner.start_command(spec)
    }

    fn resume_command(&self, spec: &SessionSpec, vendor_session_id: &str) -> CommandSpec {
        self.inner.resume_command(spec, vendor_session_id)
    }

    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<AgentEvent> {
        if let Some(question) = line.strip_prefix("GINKA_ASK ") {
            return vec![AgentEvent::AskUser {
                id: "ask-1".into(),
                question: question.into(),
                options: vec!["SQLite".into(), "Postgres".into()],
                questions: Vec::new(),
            }];
        }
        self.inner.parse_line(line, state)
    }

    fn supports_steer(&self) -> bool {
        self.inner.supports_steer()
    }

    fn encode_user_message(&self, text: &str) -> Option<String> {
        self.inner.encode_user_message(text)
    }

    fn supports_responses(&self) -> bool {
        true
    }

    fn encode_response(&self, _request_id: &str, response: &str) -> Option<String> {
        self.inner.encode_user_message(response)
    }
}

impl RestartDriver {
    fn new(program: &str, script: &std::path::Path) -> Self {
        Self {
            inner: CodexDriver::with_program(program)
                .with_exec()
                .with_env("GINKA_FAKE_AGENT_SCRIPT", script.to_string_lossy()),
        }
    }
}

impl AgentDriver for RestartDriver {
    fn id(&self) -> &'static str {
        "restart-codex"
    }

    fn display_name(&self) -> &'static str {
        "Restart Codex"
    }

    fn models(&self) -> Vec<ginka_protocol::ProviderModel> {
        self.inner.models()
    }

    fn program(&self) -> &str {
        self.inner.program()
    }

    fn probe_command(&self) -> CommandSpec {
        self.inner.probe_command()
    }

    fn parse_version(&self, output: &str) -> Option<String> {
        self.inner.parse_version(output)
    }

    fn start_command(&self, spec: &SessionSpec) -> CommandSpec {
        self.inner.start_command(spec)
    }

    fn resume_command(&self, spec: &SessionSpec, vendor_session_id: &str) -> CommandSpec {
        self.inner.resume_command(spec, vendor_session_id)
    }

    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<ginka_protocol::AgentEvent> {
        self.inner.parse_line(line, state)
    }

    fn apply_options(
        &self,
        _before: &ginka_protocol::SessionOptions,
        _after: &ginka_protocol::SessionOptions,
    ) -> ginka_protocol::OptionOutcome {
        ginka_protocol::OptionOutcome::RestartRequired
    }
}

/// The vendors' default homes, kept out of the real one.
fn cli_roots(home: &std::path::Path) -> ginka_core::cli_sessions::Roots {
    ginka_core::cli_sessions::Roots {
        claude: Some(home.join(".claude")),
        codex: Some(home.join(".codex")),
    }
}

struct Fixture {
    service: Service,
    /// What a restart needs to build the same daemon again: its state
    /// directory, its database file and its drivers.
    paths: Paths,
    db_path: std::path::PathBuf,
    recorder: Arc<Recorder>,
    workspace: WorkspaceId,
    script: std::path::PathBuf,
    _home: tempfile::TempDir,
    /// Kept alive: dropping it removes the repository under test.
    _work: tempfile::TempDir,
}

impl Fixture {
    /// A registered project with one workspace, and a `claude` driver that
    /// actually runs the fake agent.
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(home.path().join("state"));
        paths.ensure().unwrap();

        // One script file per fixture, rewritten before each turn: the agent
        // reads it when it starts, so a follow-up re-runs whatever is there.
        let script = work.path().join("agent-script.txt");
        let recorder = Arc::new(Recorder::default());
        let drivers = Self::drivers(&script);
        let db_path = home.path().join("fixture.db");
        let mut service =
            Service::new(paths.clone(), db::open(&db_path).unwrap(), recorder.clone())
                .with_cli_roots(cli_roots(home.path()))
                .with_drivers(drivers);

        let root = work.path().join("comet");
        support::repository(&root);
        service
            .handle(Request::AddProject {
                path: root,
                label: None,
            })
            .unwrap();
        let workspace = match service
            .handle(Request::CreateWorkspace {
                project: ProjectName("comet".into()),
                branch: "harbor".into(),
                base: None,
            })
            .unwrap()
        {
            Response::Workspace { workspace } => workspace.id(),
            other => panic!("expected a workspace, got {other:?}"),
        };

        Self {
            service,
            paths,
            db_path,
            recorder,
            workspace,
            script,
            _home: home,
            _work: work,
        }
    }

    /// Stop this daemon and start another over the same state, the way a
    /// restart does: nothing held in memory survives, only what was stored.
    fn restart(&mut self) {
        self.restart_with(|service| service);
    }

    /// The same, with the service set up further by `finish`.
    fn restart_with(&mut self, finish: impl FnOnce(Service) -> Service) {
        let service = Service::new(
            self.paths.clone(),
            db::open(&self.db_path).unwrap(),
            self.recorder.clone(),
        )
        .with_cli_roots(cli_roots(self._home.path()))
        .with_drivers(Self::drivers(&self.script));
        self.service = finish(service);
    }

    /// Run `codex` over the fake app server instead of scripted `exec`.
    fn use_codex_app_server(&mut self) {
        let mut drivers = Self::drivers(&self.script);
        drivers.insert(Arc::new(CodexDriver::with_program(FAKE_AGENT)));
        self.service = Service::new(
            self.paths.clone(),
            db::open(&self.db_path).unwrap(),
            self.recorder.clone(),
        )
        .with_cli_roots(cli_roots(self._home.path()))
        .with_drivers(drivers);
    }

    /// The drivers every fixture daemon runs: the fake agent behind each.
    fn drivers(script: &std::path::Path) -> Registry {
        let mut drivers = Registry::with_defaults();
        drivers.insert(Arc::new(
            ClaudeDriver::with_program(FAKE_AGENT)
                .with_env("GINKA_FAKE_AGENT_SCRIPT", script.to_string_lossy()),
        ));
        // The same fake agent behind a driver that cannot steer, so the
        // fallback — queue the follow-up, resume afterwards — stays covered.
        drivers.insert(Arc::new(
            ginka_core::driver::codex::CodexDriver::with_program(FAKE_AGENT)
                .with_exec()
                .with_env("GINKA_FAKE_AGENT_SCRIPT", script.to_string_lossy()),
        ));
        drivers.insert(Arc::new(RestartDriver::new(FAKE_AGENT, script)));
        drivers.insert(Arc::new(ResponseDriver::new(FAKE_AGENT, script)));
        drivers.insert(Arc::new(
            ginka_core::driver::acp::AcpDriver::gemini().with_program(FAKE_AGENT),
        ));
        drivers.insert(Arc::new(
            ginka_core::driver::acp::AcpDriver::built_in().with_program(FAKE_AGENT),
        ));
        drivers
    }

    /// Point the agent at `script`, and start a session with `prompt`.
    fn start(&mut self, script: &str, prompt: &str) -> SessionId {
        self.start_with("claude", script, prompt)
    }

    /// The same, against a named driver.
    fn start_with(&mut self, agent: &str, script: &str, prompt: &str) -> SessionId {
        std::fs::write(&self.script, script).unwrap();
        match self
            .service
            .handle(Request::StartSession {
                workspace: self.workspace.clone(),
                agent: agent.into(),
                prompt: prompt.into(),
                model: None,
                reasoning_effort: None,
                service_tier: None,
                account: None,
                access_mode: None,
                origin: None,
            })
            .unwrap()
        {
            Response::Session { session } => session.id,
            other => panic!("expected a session, got {other:?}"),
        }
    }

    fn state(&mut self, id: &SessionId) -> SessionState {
        match self
            .service
            .handle(Request::ListSessions {
                workspace: None,
                origin: None,
            })
            .unwrap()
        {
            Response::Sessions { sessions } => {
                sessions
                    .into_iter()
                    .find(|session| &session.id == id)
                    .expect("the session is stored")
                    .state
            }
            other => panic!("expected sessions, got {other:?}"),
        }
    }

    fn wait_for_state(&mut self, id: &SessionId, wanted: SessionState) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let state = self.state(id);
            if state == wanted {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the session never reached {wanted:?}; last state was {state:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait for a session to reach a state it will not leave.
    fn settle(&mut self, id: &SessionId) -> SessionState {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let state = self.state(id);
            if !matches!(
                state,
                SessionState::Starting | SessionState::Running | SessionState::AwaitingInput
            ) {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "the session never left {state:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A path in the test's own scratch directory.
    fn path(&self, name: &str) -> std::path::PathBuf {
        self._work.path().join(name)
    }

    /// Where the workspace's worktree is on disk.
    fn workspace_path(&mut self) -> std::path::PathBuf {
        match self
            .service
            .handle(Request::ListWorkspaces { project: None })
            .unwrap()
        {
            Response::Workspaces { workspaces } => {
                workspaces
                    .into_iter()
                    .find(|summary| summary.id() == self.workspace)
                    .expect("the workspace is listed")
                    .worktree
                    .path
            }
            other => panic!("expected workspaces, got {other:?}"),
        }
    }

    fn checkpoints(&mut self) -> Vec<ginka_protocol::model::Checkpoint> {
        match self
            .service
            .handle(Request::ListCheckpoints {
                workspace: self.workspace.clone(),
            })
            .unwrap()
        {
            Response::Checkpoints { checkpoints } => checkpoints,
            other => panic!("expected checkpoints, got {other:?}"),
        }
    }

    /// Wait until the transcript holds the turn boundaries `done` accepts.
    fn wait_for(&mut self, session: &SessionId, done: impl Fn(&[u32]) -> bool) -> Vec<u32> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let turns: Vec<u32> = self
                .transcript(session)
                .iter()
                .filter_map(|entry| match entry {
                    TranscriptPayload::Agent {
                        event: AgentEvent::TurnEnd { turn },
                    } => Some(*turn),
                    _ => None,
                })
                .collect();
            if done(&turns) {
                return turns;
            }
            assert!(
                Instant::now() < deadline,
                "the turns never arrived: {turns:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Ask the service, and take the answer.
    fn ask(&mut self, request: Request) -> Response {
        self.service
            .handle(request)
            .unwrap_or_else(|error| panic!("request failed: {error}"))
    }

    /// The transcript once the agent has said `needle`, or a panic after a
    /// while: a turn started by a request lands asynchronously, so its state
    /// alone cannot say whether it has begun.
    fn wait_for_said(&mut self, id: &SessionId, needle: &str) -> Vec<TranscriptPayload> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let transcript = self.transcript(id);
            if spoken(&transcript).contains(needle) {
                self.settle(id);
                return self.transcript(id);
            }
            assert!(
                Instant::now() < deadline,
                "the agent never said {needle:?}: {transcript:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// The stored session, as the daemon has it.
    fn stored(&mut self, id: &SessionId) -> ginka_protocol::model::Session {
        match self
            .service
            .handle(Request::ListSessions {
                workspace: None,
                origin: None,
            })
            .unwrap()
        {
            Response::Sessions { sessions } => sessions
                .into_iter()
                .find(|session| &session.id == id)
                .expect("the session is stored"),
            other => panic!("expected sessions, got {other:?}"),
        }
    }

    fn transcript(&mut self, id: &SessionId) -> Vec<TranscriptPayload> {
        match self
            .service
            .handle(Request::SessionTranscript {
                session: id.clone(),
                after: None,
                limit: None,
            })
            .unwrap()
        {
            Response::Transcript { entries } => {
                entries.into_iter().map(|entry| entry.payload).collect()
            }
            other => panic!("expected a transcript, got {other:?}"),
        }
    }

    /// The stored transcript, positions and all.
    fn transcript_entries(
        &mut self,
        id: &SessionId,
    ) -> Vec<ginka_protocol::model::TranscriptEntry> {
        match self.ask(Request::SessionTranscript {
            session: id.clone(),
            after: None,
            limit: None,
        }) {
            Response::Transcript { entries } => entries,
            other => panic!("expected a transcript, got {other:?}"),
        }
    }
}

/// The text an agent produced, concatenated.
fn spoken(transcript: &[TranscriptPayload]) -> String {
    transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::Agent {
                event: AgentEvent::TextDelta { text },
            } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_goal_starts_its_own_turns_until_it_is_met_or_stopped() {
    let mut fixture = Fixture::new();
    let script = |said: &str| {
        [
            r#"{"type":"thread.started","thread_id":"goal-thread"}"#.to_string(),
            "#sleep 150".to_string(),
            format!(
                r#"{{"type":"item.completed","item":{{"id":"i1","item_type":"agent_message","text":"{said}"}}}}"#
            ),
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#.to_string(),
        ]
        .join("\n")
    };
    let prompts = |fixture: &mut Fixture, session: &SessionId| {
        fixture
            .transcript(session)
            .iter()
            .filter(|entry| matches!(entry, TranscriptPayload::User { .. }))
            .count()
    };
    let wait_for_prompts = |fixture: &mut Fixture, session: &SessionId, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while prompts(fixture, session) < count {
            assert!(Instant::now() < deadline, "the goal went on");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let session = fixture.start_with("codex", &script("Some of it is done"), "/goal Ship it");
    wait_for_prompts(&mut fixture, &session, 3);
    assert!(
        format!("{:?}", fixture.transcript(&session))
            .contains("Continue toward the goal (2 of 20)")
    );

    // Stopped by the reader, it waits to be resumed.
    fixture.ask(Request::CancelSession {
        session: session.clone(),
    });
    fixture.wait_for_state(&session, SessionState::Cancelled);
    let stopped = prompts(&mut fixture, &session);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(prompts(&mut fixture, &session), stopped);

    std::fs::write(&fixture.script, script("All of it.\\n\\nGOAL MET")).unwrap();
    let say = |text: &str| Request::SendMessage {
        session: session.clone(),
        text: text.into(),
    };
    fixture.ask(say("/goal resume"));
    fixture.wait_for_said(&session, "GOAL MET");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        prompts(&mut fixture, &session),
        stopped + 1,
        "met, so it ended"
    );
    assert!(
        fixture.service.handle(say("/goal resume")).is_err(),
        "a goal that is met is forgotten"
    );
}

#[test]
fn a_goal_goes_on_when_its_conversation_is_given_more_access_mid_turn() {
    // Only `/plan` holds a goal: a turn that was launched before the user
    // widened the conversation ran narrower too, and is not one.
    let mut fixture = Fixture::new();
    let script = [
        r#"{"type":"thread.started","thread_id":"goal-access"}"#,
        "#sleep 400",
        r#"{"type":"item.completed","item":{"id":"i1","item_type":"agent_message","text":{args_json}}}"#,
        r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
    ]
    .join("\n");
    let session = fixture.start_with("codex", &script, "/goal Ship it");
    fixture.ask(Request::SetSessionAccess {
        session: session.clone(),
        access_mode: ginka_protocol::AccessMode::Full,
    });
    let told = spoken(&fixture.wait_for_said(&session, "resume goal-access"));
    let second = &told[told.find("resume goal-access").unwrap()..];
    assert!(
        second.contains("sandbox_mode=\"danger-full-access\""),
        "{second}"
    );
    fixture.ask(Request::CancelSession { session });
}

#[test]
fn a_goal_survives_turns_and_a_daemon_restart_until_cleared() {
    let mut fixture = Fixture::new();
    let script = [
        r#"{"type":"thread.started","thread_id":"goal-thread"}"#,
        r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
        // Waits for the reader, so each turn here is one the test sent.
        r#"{"type":"item.completed","item":{"id":"i1","item_type":"agent_message","text":"GOAL BLOCKED"}}"#,
        r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
    ]
    .join("\n");
    let session = fixture.start_with("codex", &script, "/goal Ship the parser");
    let first = spoken(&fixture.wait_for_said(&session, "Ship the parser"));
    assert!(first.contains("durable goal"), "{first}");
    assert!(!format!("{:?}", fixture.transcript(&session)).contains("/goal Ship"));

    fixture.restart();
    assert_eq!(
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: "What next?".into(),
        }),
        Response::Ack
    );
    let second = spoken(&fixture.wait_for_said(&session, "What next?"));
    assert!(second.contains("durable goal: Ship the parser"), "{second}");

    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: None,
        agent: None,
        model: None,
        account: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a forked session, got {other:?}"),
    };
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "Check the fork".into(),
    });
    let fork_answer = spoken(&fixture.wait_for_said(&forked.id, "Check the fork"));
    assert!(
        fork_answer.contains("durable goal: Ship the parser"),
        "{fork_answer}"
    );

    assert_eq!(
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: "/goal done".into(),
        }),
        Response::Ack
    );
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "Report status".into(),
    });
    let third = spoken(&fixture.wait_for_said(&session, "Report status"));
    assert_eq!(
        third.matches("durable goal: Ship the parser").count(),
        2,
        "{third}"
    );
}

#[test]
fn side_questions_start_separate_sessions_and_btw_is_read_only() {
    let mut fixture = Fixture::new();
    let script = [
        r#"{"type":"thread.started","thread_id":"side-thread"}"#,
        r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
        r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
    ]
    .join("\n");
    let main = fixture.start_with("codex", &script, "Investigate the parser");
    fixture.wait_for_said(&main, "Investigate the parser");
    let main_before = fixture.transcript(&main);

    let side = match fixture.ask(Request::SendMessage {
        session: main.clone(),
        text: "/side Could this use a tokenizer?".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a side session, got {other:?}"),
    };
    assert_ne!(side.id, main);
    let of_main = |kind| {
        Some(ginka_protocol::model::SideOf {
            session: main.clone(),
            kind,
        })
    };
    assert_eq!(side.side_of, of_main(ginka_protocol::model::SideKind::Side));
    let side_answer = spoken(&fixture.wait_for_said(&side.id, "Could this use a tokenizer?"));
    assert!(
        side_answer.contains("Investigate the parser"),
        "{side_answer}"
    );
    assert_eq!(fixture.transcript(&main), main_before);

    let empty_side = match fixture.ask(Request::SendMessage {
        session: main.clone(),
        text: "/side".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected an empty side session, got {other:?}"),
    };
    assert_eq!(empty_side.state, SessionState::Idle);
    assert!(fixture.transcript(&empty_side.id).is_empty());
    assert_eq!(fixture.transcript(&main), main_before);
    fixture.ask(Request::SendMessage {
        session: empty_side.id.clone(),
        text: "What should I check?".into(),
    });
    let empty_side_answer = spoken(&fixture.wait_for_said(&empty_side.id, "What should I check?"));
    assert!(empty_side_answer.contains("Investigate the parser"));
    assert_eq!(fixture.transcript(&main), main_before);

    let btw = match fixture.ask(Request::SendMessage {
        session: main.clone(),
        text: "/btw What is a token?".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a btw session, got {other:?}"),
    };
    assert_eq!(btw.access_mode, ginka_protocol::AccessMode::ReadOnly);
    assert_eq!(btw.side_of, of_main(ginka_protocol::model::SideKind::Btw));
    // Asked from the conversation, not instead of it: the workspace is still
    // shown as what the reader was working on.
    let Response::Workspaces { workspaces } =
        fixture.ask(Request::ListWorkspaces { project: None })
    else {
        panic!("expected workspaces");
    };
    assert_eq!(
        workspaces[0].session.as_ref().map(|shown| &shown.id),
        Some(&main)
    );
    let btw_answer = spoken(&fixture.wait_for_said(&btw.id, "What is a token?"));
    assert!(btw_answer.contains("--sandbox read-only"), "{btw_answer}");
    assert_eq!(fixture.transcript(&main), main_before);
}

#[test]
fn a_session_records_the_prompt_and_the_agents_answer() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"on it","session_id":"vendor-1","usage":{"input_tokens":3,"output_tokens":2}}"#,
        ]
        .join("\n"),
        "write the test first",
    );

    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let transcript = fixture.transcript(&session);
    assert_eq!(
        transcript.first(),
        Some(&TranscriptPayload::User {
            text: "write the test first".into()
        }),
        "the prompt opens the transcript"
    );
    assert_eq!(spoken(&transcript), "on it");
    assert!(
        transcript.iter().any(|entry| matches!(
            entry,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnStarted {
                    provider: Some(provider),
                    model: None,
                    reasoning_effort: None,
                    service_tier: None,
                }
            } if provider == "claude"
        )),
        "the supervisor records effective turn provenance before vendor output: {transcript:?}"
    );
    assert!(
        transcript.iter().any(|entry| matches!(
            entry,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnEnd { turn: 1 }
            }
        )),
        "the turn boundary is recorded: {transcript:?}"
    );
}

#[test]
fn manual_compaction_is_an_idle_resumed_turn_owned_by_the_provider() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "response-agent",
        &[
            r#"{"type":"system","subtype":"init","session_id":"compact-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"compact-1"}"#,
        ]
        .join("\n"),
        "inspect the repository",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    assert_eq!(
        fixture.ask(Request::CompactSession {
            session: session.clone(),
        }),
        Response::Ack
    );
    fixture.wait_for(&session, |turns| turns.len() == 2);

    assert!(
        !fixture
            .transcript(&session)
            .iter()
            .any(|entry| matches!(entry, TranscriptPayload::User { text } if text == "/compact")),
        "provider controls are not ordinary user prompts"
    );
}

#[test]
fn manual_compaction_refuses_an_active_turn_instead_of_queuing() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "response-agent",
        &[
            r#"{"type":"system","subtype":"init","session_id":"compact-busy"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
            "#sleep 60000",
        ]
        .join("\n"),
        "keep working",
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while spoken(&fixture.transcript(&session)).is_empty() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    let error = fixture
        .service
        .handle(Request::CompactSession {
            session: session.clone(),
        })
        .expect_err("compaction must not be queued behind a running turn");
    assert_eq!(error.code, "failed");
    assert!(error.message.contains("still working"));
    fixture
        .service
        .handle(Request::CancelSession { session })
        .unwrap();
}

#[test]
fn manual_compaction_refuses_a_provider_without_an_explicit_operation() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"claude-compact"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"claude-compact"}"#,
        ]
        .join("\n"),
        "inspect the repository",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let error = fixture
        .service
        .handle(Request::CompactSession { session })
        .expect_err("unsupported providers must not receive a guessed command");
    assert_eq!(error.code, "failed");
    assert!(error.message.contains("does not support"));
}

#[test]
fn a_message_makes_a_cleaned_up_folder_again_and_goes_on_in_it() {
    let mut fixture = Fixture::new();
    let workspace = match fixture.ask(Request::CreateWorkspace {
        project: fixture.workspace.parts().unwrap().0,
        branch: "topic".into(),
        base: None,
    }) {
        Response::Workspace { workspace } => workspace,
        other => panic!("expected a workspace, got {other:?}"),
    };
    let (id, path) = (workspace.id(), workspace.worktree.path);
    fixture.workspace = id.clone();
    let reply = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"v-1"}"#;
    let session = fixture.start(reply, "begin");
    fixture.wait_for_state(&session, SessionState::Finished);
    fixture.ask(Request::ArchiveWorkspace {
        workspace: id.clone(),
        archived: true,
    });
    fixture.ask(Request::UpdateDaemonSettings {
        key: "cleanup_archived_days".into(),
        value: "30".into(),
    });

    // The cleanup takes the service the way the daemon shares it.
    let spare = tempfile::tempdir().unwrap();
    let stand_in = Service::new(
        Paths::with_root(spare.path().to_path_buf()),
        db::open_in_memory().unwrap(),
        Arc::new(ginka_core::service::NullSink),
    );
    let shared = std::sync::Mutex::new(std::mem::replace(&mut fixture.service, stand_in));
    let later = chrono::Utc::now().timestamp() + 31 * 24 * 60 * 60;
    assert_eq!(
        ginka_core::service::clean_up_shared(&shared, later),
        std::slice::from_ref(&id)
    );
    fixture.service = shared.into_inner().unwrap();
    assert!(!path.exists());
    assert!(
        !fixture.transcript(&session).is_empty(),
        "still there to be read"
    );

    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "one more thing".into(),
    });
    fixture.wait_for_state(&session, SessionState::Finished);
    assert!(path.join("README.md").exists());
    let Response::Workspaces { workspaces } =
        fixture.ask(Request::ListWorkspaces { project: None })
    else {
        panic!("expected workspaces")
    };
    let row = workspaces.iter().find(|row| row.id() == id).unwrap();
    assert!(!row.worktree.archived && row.worktree.cleaned_at.is_none());
}

#[test]
fn a_message_brings_back_what_a_rule_archived_but_not_what_the_user_did() {
    let mut fixture = Fixture::new();
    // The fixture works in the project's own checkout, which no rule touches.
    let workspace = match fixture.ask(Request::CreateWorkspace {
        project: fixture.workspace.parts().unwrap().0,
        branch: "topic".into(),
        base: None,
    }) {
        Response::Workspace { workspace } => workspace.id(),
        other => panic!("expected a workspace, got {other:?}"),
    };
    fixture.workspace = workspace.clone();
    let reply = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"v-1"}"#;
    let asking = [
        r#"{"type":"system","subtype":"init","session_id":"v-1"}"#,
        "GINKA_ASK Which?",
        "#read",
        reply,
    ]
    .join("\n");
    let session = fixture.start_with("response-agent", &asking, "begin");
    fixture.wait_for_state(&session, SessionState::AwaitingInput);
    fixture.ask(Request::UpdateDaemonSettings {
        key: "archive_idle_days".into(),
        value: "7".into(),
    });
    let archived = |fixture: &mut Fixture| {
        let Response::Workspaces { workspaces } =
            fixture.ask(Request::ListWorkspaces { project: None })
        else {
            panic!("expected workspaces")
        };
        let row = workspaces.iter().find(|row| row.id() == workspace).unwrap();
        row.worktree.archived
    };
    let later = chrono::Utc::now().timestamp() + 8 * 24 * 60 * 60;
    fixture.service.archive_due(later);
    assert!(
        !archived(&mut fixture),
        "its agent is waiting for an answer"
    );

    fixture.ask(Request::RespondToAgent {
        session: session.clone(),
        request_id: "ask-1".into(),
        response: "yes".into(),
    });
    fixture.wait_for_state(&session, SessionState::Finished);
    fixture.service.archive_due(later);
    assert!(archived(&mut fixture));

    std::fs::write(&fixture.script, reply).unwrap();
    let message = Request::SendMessage {
        session: session.clone(),
        text: "one more thing".into(),
    };
    fixture.ask(message.clone());
    assert!(!archived(&mut fixture));

    fixture.wait_for_state(&session, SessionState::Finished);
    fixture.ask(Request::ArchiveWorkspace {
        workspace: workspace.clone(),
        archived: true,
    });
    fixture.ask(message);
    assert!(archived(&mut fixture), "the user's own choice stands");
}

#[test]
fn a_question_or_a_message_wakes_a_workspace_put_aside() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "response-agent",
        &[
            r#"{"type":"system","subtype":"init","session_id":"curious-1"}"#,
            "GINKA_ASK First?",
            "#read",
            "GINKA_ASK Second?",
            "#read",
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"curious-1"}"#,
        ]
        .join("\n"),
        "ask me things",
    );
    fixture.wait_for_state(&session, SessionState::AwaitingInput);
    let Response::Workspaces { workspaces } =
        fixture.ask(Request::ListWorkspaces { project: None })
    else {
        panic!("expected workspaces")
    };
    let workspace = workspaces
        .iter()
        .find(|row| {
            row.session
                .as_ref()
                .is_some_and(|found| found.id == session)
        })
        .unwrap()
        .id();
    let snooze = Request::SnoozeWorkspace {
        workspace: workspace.clone(),
        until: Some(ginka_protocol::model::SNOOZED_INDEFINITELY),
    };
    let snoozed = |fixture: &mut Fixture| {
        let Response::Workspaces { workspaces } =
            fixture.ask(Request::ListWorkspaces { project: None })
        else {
            panic!("expected workspaces")
        };
        let row = workspaces.iter().find(|row| row.id() == workspace).unwrap();
        row.worktree.snoozed_until.is_some()
    };
    fixture.ask(snooze.clone());
    assert!(snoozed(&mut fixture));
    fixture.ask(Request::RespondToAgent {
        session: session.clone(),
        request_id: "ask-1".into(),
        response: "yes".into(),
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while snoozed(&mut fixture) {
        assert!(std::time::Instant::now() < deadline, "the question woke it");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    fixture.ask(snooze);
    assert!(snoozed(&mut fixture));
    fixture.ask(Request::QueueMessage {
        session,
        text: "and then this".into(),
    });
    assert!(!snoozed(&mut fixture), "a message woke it");
}

#[test]
fn a_response_is_delivered_only_to_the_request_the_agent_is_waiting_on() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "response-agent",
        &[
            r#"{"type":"system","subtype":"init","session_id":"interactive-1"}"#,
            "GINKA_ASK Which database?",
            "#read",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"using {stdin}"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"interactive-1"}"#,
        ]
        .join("\n"),
        "choose the storage",
    );
    fixture.wait_for_state(&session, SessionState::AwaitingInput);

    let wrong = fixture
        .service
        .handle(Request::RespondToAgent {
            session: session.clone(),
            request_id: "some-other-request".into(),
            response: "Redis".into(),
        })
        .expect_err("a stale card must not become an ordinary follow-up");
    assert_eq!(wrong.code, "failed");
    assert_eq!(fixture.state(&session), SessionState::AwaitingInput);

    assert_eq!(
        fixture.ask(Request::RespondToAgent {
            session: session.clone(),
            request_id: "ask-1".into(),
            response: "SQLite".into(),
        }),
        Response::Ack
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let transcript = fixture.transcript(&session);
    assert!(transcript.iter().any(|entry| matches!(
        entry,
        TranscriptPayload::Response {
            request_id,
            text,
        } if request_id == "ask-1" && text == "SQLite"
    )));
    assert_eq!(spoken(&transcript), "using SQLite");
}

#[test]
fn the_vendors_session_id_is_kept_so_the_conversation_can_be_continued() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-42"}"#,
        "hello",
    );
    fixture.settle(&session);

    match fixture
        .service
        .handle(Request::ListSessions {
            workspace: None,
            origin: None,
        })
        .unwrap()
    {
        Response::Sessions { sessions } => assert_eq!(
            sessions[0].vendor_session_id.as_deref(),
            Some("vendor-42"),
            "without this the session could be replayed but not resumed"
        ),
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn events_reach_clients_while_the_agent_is_still_working() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        ]
        .join("\n"),
        "hello",
    );
    fixture.settle(&session);

    let events = fixture.recorder.all();
    assert!(
        events
            .iter()
            .any(|event| matches!(event, DaemonEvent::SessionStarted { .. })),
        "a new session is announced: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::SessionEvent {
                entry: TranscriptEntry {
                    payload: TranscriptPayload::Agent {
                        event: AgentEvent::TextDelta { .. }
                    },
                    ..
                },
                ..
            }
        )),
        "text is pushed as it arrives: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::SessionEvent {
                entry: TranscriptEntry {
                    payload: TranscriptPayload::User { .. },
                    ..
                },
                ..
            }
        )),
        "the user's own prompt is pushed too, or a window has to wait for a \
         poll to show what was just typed: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::SessionStateChanged {
                state: SessionState::Running,
                ..
            }
        )),
        "a window has to be able to show that the agent started: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            DaemonEvent::SessionStateChanged {
                state: SessionState::Finished,
                ..
            }
        )),
        "the end of the session is announced: {events:?}"
    );
}

#[test]
fn the_workspace_summary_carries_the_latest_session() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        "hello",
    );
    fixture.settle(&session);

    match fixture
        .service
        .handle(Request::ListWorkspaces { project: None })
        .unwrap()
    {
        Response::Workspaces { workspaces } => {
            let summary = workspaces
                .iter()
                .find(|summary| summary.id() == fixture.workspace)
                .expect("the workspace is listed");
            assert_eq!(
                summary.session.as_ref().map(|session| session.id.clone()),
                Some(session),
                "the sidebar needs the session without a second request"
            );
        }
        other => panic!("expected workspaces, got {other:?}"),
    }
}

#[test]
fn cancelling_stops_the_agent_rather_than_waiting_for_it() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
            "#sleep 60000",
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
        "take your time",
    );

    // Wait until the agent has actually started talking, so the cancel lands
    // on a running process rather than on one that has not spawned yet.
    let deadline = Instant::now() + Duration::from_secs(20);
    while spoken(&fixture.transcript(&session)).is_empty() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    fixture
        .service
        .handle(Request::CancelSession {
            session: session.clone(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
}

#[test]
fn cancelling_reaches_the_tools_the_agent_started() {
    // An agent's compiler or test runner is a child of the agent, and killing
    // only the agent leaves it running against the worktree.
    let mut fixture = Fixture::new();
    let pidfile = fixture.path("child.pid");
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"building"}]}}"#,
            &format!("#spawn {}", pidfile.display()),
            "#sleep 60000",
        ]
        .join("\n"),
        "build it",
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    while !pidfile.exists() {
        assert!(
            Instant::now() < deadline,
            "the agent never started its child"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let child: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(alive(child), "the child is running before the cancel");

    fixture
        .service
        .handle(Request::CancelSession {
            session: session.clone(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);

    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(child) {
        assert!(
            Instant::now() < deadline,
            "the agent's child survived the cancel"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Whether a pid is still there, asked the way the supervisor asks.
fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[test]
fn two_agents_run_in_two_workspaces_at_once() {
    // The point of worktree-per-task: one workspace's agent must not wait on
    // another's, and neither transcript may pick up the other's events.
    let mut fixture = Fixture::new();
    let second = match fixture
        .service
        .handle(Request::CreateWorkspace {
            project: ProjectName("comet".into()),
            branch: "second".into(),
            base: None,
        })
        .unwrap()
    {
        Response::Workspace { workspace } => workspace.id(),
        other => panic!("expected a workspace, got {other:?}"),
    };

    let script = [
        r#"{"type":"system","subtype":"init","session_id":"v"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[{prompt}]"}]}}"#,
        "#sleep 300",
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
    ]
    .join("\n");
    let first_session = fixture.start(&script, "first workspace");
    let second_session = match fixture
        .service
        .handle(Request::StartSession {
            workspace: second,
            agent: "claude".into(),
            prompt: "second workspace".into(),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            account: None,
            access_mode: None,
            origin: None,
        })
        .unwrap()
    {
        Response::Session { session } => session.id,
        other => panic!("expected a session, got {other:?}"),
    };

    assert_eq!(fixture.settle(&first_session), SessionState::Finished);
    assert_eq!(fixture.settle(&second_session), SessionState::Finished);
    assert!(spoken(&fixture.transcript(&first_session)).contains("first workspace"));
    let second_text = spoken(&fixture.transcript(&second_session));
    assert!(second_text.contains("second workspace"), "{second_text}");
    assert!(
        !second_text.contains("first workspace"),
        "the transcripts must not mix: {second_text}"
    );
}

#[test]
fn an_agent_that_exits_badly_leaves_a_failed_session() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            "#stderr not authenticated",
            "#exit 3",
        ]
        .join("\n"),
        "hello",
    );
    assert_eq!(fixture.settle(&session), SessionState::Failed);
}

#[test]
fn a_vendor_that_changed_its_format_fails_loudly_rather_than_reporting_silence() {
    // Exit code 0 with output the driver cannot read is the dangerous case: it
    // looks like a session that simply had nothing to say.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &["some new banner", "another unparseable line"].join("\n"),
        "hello",
    );
    assert_eq!(fixture.settle(&session), SessionState::Failed);

    match fixture
        .service
        .handle(Request::ListSessions {
            workspace: None,
            origin: None,
        })
        .unwrap()
    {
        Response::Sessions { sessions } => {
            let summary = sessions[0].summary.clone().unwrap_or_default();
            assert!(
                summary.contains("understand") || summary.contains("version"),
                "the failure has to name the cause: {summary}"
            );
        }
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn a_follow_up_sent_while_the_agent_is_busy_runs_as_a_resume_afterwards() {
    // The fallback, for a transport with no way into a running turn: hold the
    // message where the user can still see it, and open a fresh turn once the
    // current one settles (§3.3 N1).
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "codex",
        &[
            r#"{"type":"thread.started","thread_id":"vendor-9"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":"[turn:{args}]"}}"#,
            "#sleep 400",
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
        "first",
    );

    // Queued while the first turn is still going.
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "second".into(),
        })
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let transcript = fixture.transcript(&session);
        let turns = transcript
            .iter()
            .filter(|entry| {
                matches!(
                    entry,
                    TranscriptPayload::Agent {
                        event: AgentEvent::TurnEnd { .. }
                    }
                )
            })
            .count();
        if turns >= 2 {
            let spoken = spoken(&transcript);
            assert!(
                spoken.contains("resume vendor-9"),
                "the follow-up must continue the vendor's session: {spoken}"
            );
            assert_eq!(
                transcript
                    .iter()
                    .filter(|entry| matches!(entry, TranscriptPayload::User { .. }))
                    .count(),
                2,
                "both prompts are in the transcript"
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the queued follow-up never ran: {transcript:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_busy_sessions_queue_can_be_read_edited_reordered_and_trimmed() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with(
        "codex",
        &[
            r#"{"type":"thread.started","thread_id":"vendor-q"}"#,
            "#sleep 1200",
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
        "first",
    );
    for text in ["second", "third", "remove me"] {
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: text.into(),
        });
    }

    let (queued, can_send_now) = match fixture.ask(Request::QueuedMessages {
        session: session.clone(),
    }) {
        Response::QueuedMessages {
            messages,
            can_send_now,
            ..
        } => (messages, can_send_now),
        other => panic!("expected queued messages, got {other:?}"),
    };
    assert!(
        !can_send_now,
        "Codex exec must advertise that it cannot inject into the live turn"
    );
    assert_eq!(
        queued
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["second", "third", "remove me"]
    );
    assert_eq!(
        fixture
            .transcript(&session)
            .iter()
            .filter(|entry| matches!(entry, TranscriptPayload::User { .. }))
            .count(),
        1,
        "waiting prompts are queue rows, not immutable transcript entries"
    );

    fixture.ask(Request::EditQueuedMessage {
        session: session.clone(),
        id: queued[1].id,
        text: "edited third".into(),
    });
    fixture.ask(Request::MoveQueuedMessage {
        session: session.clone(),
        id: queued[1].id,
        index: 0,
    });
    fixture.ask(Request::RemoveQueuedMessage {
        session: session.clone(),
        id: queued[2].id,
    });
    let queued = match fixture.ask(Request::QueuedMessages {
        session: session.clone(),
    }) {
        Response::QueuedMessages { messages, .. } => messages,
        other => panic!("expected queued messages, got {other:?}"),
    };
    assert_eq!(
        queued
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        vec!["edited third", "second"]
    );

    let send_now = fixture.service.handle(Request::SendQueuedMessageNow {
        session: session.clone(),
        id: queued[0].id,
    });
    assert!(
        send_now.is_err(),
        "Codex exec cannot receive unsolicited input, so useful work stays running"
    );
    assert_eq!(
        match fixture.ask(Request::QueuedMessages {
            session: session.clone(),
        }) {
            Response::QueuedMessages { messages, .. } => messages.len(),
            other => panic!("expected queued messages, got {other:?}"),
        },
        2,
        "a refused send-now leaves the queue untouched"
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let users = fixture
            .transcript(&session)
            .into_iter()
            .filter_map(|entry| match entry {
                TranscriptPayload::User { text } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>();
        if users.len() >= 2 {
            assert_eq!(users[..2], ["first", "edited third"]);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the reordered prompt never dispatched"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn turns_keep_counting_across_the_processes_that_ran_them() {
    // Each turn is its own process, so a driver's own count restarts every
    // time. A transcript that says "end of turn 1" twice, and two checkpoints
    // both labelled turn 1, describe a conversation that did not happen.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        ]
        .join("\n"),
        "first",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "second".into(),
        })
        .unwrap();

    // The second turn starts asynchronously, so waiting on the session state
    // would see the first turn's `finished` and stop too early.
    let turns = fixture.wait_for(&session, |turns| turns.len() == 2);
    assert_eq!(turns, vec![1, 2]);

    let mut checkpoint_turns: Vec<u32> = fixture
        .checkpoints()
        .iter()
        .map(|checkpoint| checkpoint.turn)
        .collect();
    checkpoint_turns.sort_unstable();
    assert_eq!(
        checkpoint_turns,
        vec![0, 1, 2],
        "each turn's checkpoint has to be tellable from the others"
    );
}

#[test]
fn a_conversation_is_titled_renameable_and_forgettable() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        "Fix the parser\n\nIt drops the last token.",
    );
    fixture.settle(&session);

    let stored = fixture.stored(&session);
    assert_eq!(
        stored.title.as_deref(),
        Some("Fix the parser"),
        "a conversation is titled by what was asked of it"
    );

    fixture.ask(Request::RenameSession {
        session: session.clone(),
        title: "The tokenizer".into(),
    });
    assert_eq!(
        fixture.stored(&session).title.as_deref(),
        Some("The tokenizer")
    );

    fixture.ask(Request::RemoveSession {
        session: session.clone(),
    });
    match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => {
            assert!(sessions.iter().all(|listed| listed.id != session))
        }
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn a_fork_keeps_the_conversation_up_to_the_point_it_was_taken() {
    // Taking the same work somewhere else without losing where it came from.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"first answer"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
        ]
        .join("\n"),
        "the original",
    );
    fixture.settle(&session);
    let original = fixture.transcript(&session);
    assert!(original.len() > 2);

    // Fork at the agent's first words, dropping everything after.
    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: Some(2),
        agent: None,
        model: None,
        account: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };

    assert_eq!(forked.workspace, fixture.workspace);
    assert_eq!(
        forked.vendor_session_id, None,
        "the agent's own thread remembers past the fork point, so the fork \
         starts a thread of its own from the record instead"
    );
    assert_eq!(forked.title.as_deref(), Some("the original (fork)"));

    let copied = fixture.transcript(&forked.id);
    assert_eq!(copied.len(), 2, "up to the point it was forked at");
    assert_eq!(copied[0], original[0], "and it is the same conversation");

    // The original is untouched.
    assert_eq!(fixture.transcript(&session).len(), original.len());
}

#[test]
fn a_fork_from_the_end_branches_the_agents_thread_and_leaves_the_original_alone() {
    // Claude Code's fork: the same conversation, carried on two ways. Both
    // halves resuming one vendor thread would write into each other.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
        ]
        .join("\n"),
        "the original",
    );
    fixture.settle(&session);
    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: None,
        agent: None,
        model: None,
        account: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(forked.vendor_session_id.as_deref(), Some("vendor-1"));

    // The fork's first turn asks the agent for a branch of its thread.
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-2"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-2"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "the other way".into(),
    });
    let said = spoken(&fixture.wait_for_said(&forked.id, "--fork-session"));
    assert!(said.contains("--resume vendor-1"), "{said}");
    fixture.settle(&forked.id);
    assert_eq!(
        fixture.stored(&forked.id).vendor_session_id.as_deref(),
        Some("vendor-2"),
        "the branch is the fork's own from then on"
    );

    // The original carries on in its own thread, and so does the fork.
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "the first way".into(),
    });
    let said = spoken(&fixture.wait_for_said(&session, "--resume vendor-1"));
    assert!(!said.contains("--fork-session"), "{said}");
    fixture.settle(&session);
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "and on".into(),
    });
    spoken(&fixture.wait_for_said(&forked.id, "--resume vendor-2"));
}

#[test]
fn slash_fork_branches_the_conversation_and_sends_the_rest_there() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
        ]
        .join("\n"),
        "the original",
    );
    fixture.settle(&session);
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-3"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-3"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let forked = match fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "/fork try the other approach".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("/fork answers with the branch, got {other:?}"),
    };
    assert_ne!(forked.id, session);
    fixture.wait_for_said(&forked.id, "--fork-session");
    fixture.settle(&forked.id);
    assert!(
        !spoken(&fixture.transcript(&session)).contains("try the other approach"),
        "the original never hears what went to the branch"
    );

    // On its own, /fork opens a branch and waits.
    let idle = match fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "/fork".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(fixture.state(&idle.id), SessionState::Idle);
}

#[test]
fn a_fork_onto_another_agent_is_handed_the_record_rather_than_the_thread() {
    // The thread lives in the first vendor's store and cannot be resumed by
    // the second; the daemon's own transcript can be read by anyone. So the
    // fork gets a digest of it in front of its first prompt, once.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"I renamed the tokenizer"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
        ]
        .join("\n"),
        "tidy the parser",
    );
    fixture.settle(&session);

    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: None,
        agent: Some("codex".into()),
        model: None,
        account: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(forked.agent, "codex");
    assert_eq!(
        forked.vendor_session_id, None,
        "another vendor cannot continue this one's thread"
    );
    assert_eq!(
        forked.title.as_deref(),
        Some("tidy the parser (codex fork)")
    );
    assert_eq!(forked.summary.as_deref(), Some("moved from claude"));
    assert_eq!(
        fixture.transcript(&forked.id).len(),
        fixture.transcript(&session).len(),
        "the record came across whole"
    );

    // The fake codex echoes its arguments, which is where the prompt goes.
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"vendor-2"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "carry on".into(),
    });
    let transcript = fixture.wait_for_said(&forked.id, "carry on");
    let told = spoken(&transcript);
    assert!(
        told.contains("moved to you from another agent (claude)"),
        "the digest went to the agent: {told}"
    );
    assert!(told.contains("tidy the parser"), "{told}");
    assert!(told.contains("claude: I renamed the tokenizer"), "{told}");
    assert!(told.contains("carry on"), "{told}");
    assert!(!told.contains("resume"), "nothing to resume: {told}");
    // The reader's transcript shows what they typed, not what the agent was
    // told in front of it.
    let typed: Vec<&str> = transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(typed.last().copied(), Some("carry on"));
    assert!(typed.iter().all(|text| !text.contains("moved to you")));

    // Once the agent has a thread of its own the digest is spent.
    assert_eq!(
        fixture.stored(&forked.id).vendor_session_id.as_deref(),
        Some("vendor-2")
    );
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"vendor-2"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "and again".into(),
    });
    let again = spoken(&fixture.wait_for_said(&forked.id, "and again"));
    let second = &again[again
        .find("resume vendor-2")
        .expect("the second turn resumed")..];
    assert!(second.contains("and again"), "{second}");
    assert!(!second.contains("moved to you"), "sent once: {second}");
}

#[test]
fn a_commit_message_is_written_by_an_agent_and_pushed_when_it_lands() {
    // N9: one read-only turn on the cheap tier, answered as an event rather
    // than inline, because a model's thirty seconds must not hold every other
    // client's next request.
    let mut fixture = Fixture::new();
    let worktree = match fixture.ask(Request::ListWorkspaces { project: None }) {
        Response::Workspaces { workspaces } => workspaces
            .into_iter()
            .find(|summary| summary.id() == fixture.workspace)
            .map(|summary| summary.worktree.path)
            .unwrap(),
        other => panic!("expected workspaces, got {other:?}"),
    };
    std::fs::write(worktree.join("parser.rs"), "fn parse() {}\n").unwrap();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"one-shot"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"\"Add a parser stub\"\n\nIt parses nothing yet."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one-shot"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    match fixture.ask(Request::GenerateCommitMessage {
        workspace: fixture.workspace.clone(),
        generation_id: None,
        agent: Some("claude".into()),
        staged: false,
        paths: Vec::new(),
    }) {
        Response::Ack => {}
        other => panic!("expected an ack, got {other:?}"),
    }

    let deadline = Instant::now() + Duration::from_secs(30);
    let (message, error) = loop {
        let found = fixture
            .recorder
            .all()
            .into_iter()
            .find_map(|event| match event {
                DaemonEvent::CommitMessageGenerated { message, error, .. } => {
                    Some((message, error))
                }
                _ => None,
            });
        if let Some(found) = found {
            break found;
        }
        assert!(Instant::now() < deadline, "no message was ever pushed");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(error, None);
    assert_eq!(
        message.as_deref(),
        Some("Add a parser stub\n\nIt parses nothing yet.\n"),
        "unquoted, subject and body apart, as git takes it"
    );
    // No session was made for it: a one-shot is not a conversation.
    match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => assert!(sessions.is_empty()),
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn selected_commit_message_generation_excludes_other_staged_and_unstaged_work() {
    let mut fixture = Fixture::new();
    let worktree = match fixture.ask(Request::ListWorkspaces { project: None }) {
        Response::Workspaces { workspaces } => workspaces
            .into_iter()
            .find(|summary| summary.id() == fixture.workspace)
            .map(|summary| summary.worktree.path)
            .unwrap(),
        other => panic!("expected workspaces, got {other:?}"),
    };
    std::fs::write(worktree.join("[new].txt"), "SELECTED_CURRENT\n").unwrap();
    std::fs::write(worktree.join("other.txt"), "EXCLUDED_STAGED\n").unwrap();
    support::git(&worktree, &["add", "other.txt"]);
    std::fs::write(worktree.join("other.txt"), "EXCLUDED_UNSTAGED\n").unwrap();
    let staged = support::git(&worktree, &["diff", "--cached"]);
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"one-shot"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{prompt_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one-shot"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    assert!(matches!(
        fixture.ask(Request::GenerateCommitMessage {
            workspace: fixture.workspace.clone(),
            generation_id: Some("selected-test".into()),
            agent: Some("claude".into()),
            staged: false,
            paths: vec!["[new].txt".into()],
        }),
        Response::Ack
    ));
    let deadline = Instant::now() + Duration::from_secs(30);
    let message = loop {
        if let Some((message, error)) = fixture.recorder.all().into_iter().find_map(|event| {
            if let DaemonEvent::CommitMessageGenerated {
                generation_id,
                message,
                error,
                ..
            } = event
            {
                assert_eq!(generation_id.as_deref(), Some("selected-test"));
                Some((message, error))
            } else {
                None
            }
        }) {
            assert_eq!(error, None);
            break message.unwrap();
        }
        assert!(Instant::now() < deadline, "no message was ever pushed");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(message.contains("[new].txt"), "{message}");
    assert!(message.contains("SELECTED_CURRENT"), "{message}");
    assert!(!message.contains("EXCLUDED_STAGED"), "{message}");
    assert!(!message.contains("EXCLUDED_UNSTAGED"), "{message}");
    assert!(!message.contains("other.txt"), "{message}");
    assert_eq!(support::git(&worktree, &["diff", "--cached"]), staged);
}

#[test]
fn a_clean_worktree_has_no_commit_message_to_write() {
    let mut fixture = Fixture::new();
    fixture.ask(Request::GenerateCommitMessage {
        workspace: fixture.workspace.clone(),
        generation_id: None,
        agent: Some("claude".into()),
        staged: false,
        paths: Vec::new(),
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(error) = fixture
            .recorder
            .all()
            .into_iter()
            .find_map(|event| match event {
                DaemonEvent::CommitMessageGenerated { error, .. } => Some(error),
                _ => None,
            })
        {
            assert!(error.unwrap_or_default().contains("clean"));
            return;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_conversations_access_mode_can_be_changed_for_its_later_turns() {
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-access"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "look only".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: Some(ginka_protocol::AccessMode::ReadOnly),
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    fixture.wait_for_said(&session.id, "look only");

    // Wider, then narrower again: the same conversation and the same thread.
    for (mode, sandbox, text) in [
        (
            ginka_protocol::AccessMode::Full,
            "danger-full-access",
            "now do it",
        ),
        (
            ginka_protocol::AccessMode::ReadOnly,
            "read-only",
            "only look again",
        ),
    ] {
        let changed = match fixture.ask(Request::SetSessionAccess {
            session: session.id.clone(),
            access_mode: mode,
        }) {
            Response::Session { session } => session,
            other => panic!("expected a session, got {other:?}"),
        };
        assert_eq!(changed.id, session.id);
        assert_eq!(changed.access_mode, mode);
        assert_eq!(fixture.stored(&session.id).access_mode, mode);
        fixture.ask(Request::SendMessage {
            session: session.id.clone(),
            text: text.into(),
        });
        let told = spoken(&fixture.wait_for_said(&session.id, text));
        let turn = &told[told.rfind("resume t-access").expect("resumed")..];
        assert!(
            turn.contains(&format!("sandbox_mode=\"{sandbox}\"")),
            "{turn}"
        );
    }
}

#[test]
fn a_sessions_access_mode_is_kept_and_a_follow_up_runs_under_it() {
    // N2: the mode is a launch argument on every transport, so a follow-up
    // has to be started with the one the conversation was, not the default.
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-1"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "look only".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: Some(ginka_protocol::AccessMode::ReadOnly),
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(session.access_mode, ginka_protocol::AccessMode::ReadOnly);
    let told = spoken(&fixture.wait_for_said(&session.id, "look only"));
    assert!(told.contains("--sandbox read-only"), "{told}");

    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "and again".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "and again"));
    let second = &told[told.find("resume t-1").expect("resumed")..];
    assert!(
        second.contains("sandbox_mode=\"read-only\""),
        "the same mode: {second}"
    );
    assert_eq!(
        fixture.stored(&session.id).access_mode,
        ginka_protocol::AccessMode::ReadOnly,
        "and it is what the record says"
    );

    // Unnamed, the mode is `ask`, which on Codex is what `exec` does on its
    // own: nothing is said about the sandbox.
    let plain = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "just edit".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: None,
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(plain.access_mode, ginka_protocol::AccessMode::Ask);
    let told = spoken(&fixture.wait_for_said(&plain.id, "just edit"));
    assert!(
        !told.contains("--sandbox") && !told.contains("--full-auto"),
        "{told}"
    );
}

#[test]
fn a_sessions_reasoning_and_tier_are_kept_and_reused_on_follow_up() {
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-options"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "think carefully".into(),
        model: Some("gpt-next".into()),
        reasoning_effort: Some("high".into()),
        service_tier: Some("priority".into()),
        account: None,
        access_mode: None,
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(session.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(session.service_tier.as_deref(), Some("priority"));
    let told = spoken(&fixture.wait_for_said(&session.id, "think carefully"));
    assert!(told.contains("model_reasoning_effort=\"high\""), "{told}");
    assert!(told.contains("service_tier=\"priority\""), "{told}");

    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "continue".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "continue"));
    let second = &told[told.find("resume t-options").expect("resumed")..];
    assert!(
        second.contains("model_reasoning_effort=\"high\""),
        "{second}"
    );
    assert!(second.contains("service_tier=\"priority\""), "{second}");
}

#[test]
fn absorbed_options_update_the_next_turn_of_an_existing_session() {
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-update-options"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            "#sleep 300",
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "begin".into(),
        model: Some("gpt-old".into()),
        reasoning_effort: Some("low".into()),
        service_tier: None,
        account: None,
        access_mode: None,
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    fixture.wait_for_said(&session.id, "begin");

    let updated = match fixture.ask(Request::UpdateSessionOptions {
        session: session.id.clone(),
        model: Some("gpt-next".into()),
        reasoning_effort: Some("high".into()),
        service_tier: Some("priority".into()),
    }) {
        Response::SessionOptionsApplied { session, outcome } => {
            assert_eq!(outcome, ginka_protocol::OptionOutcome::Absorbed);
            session
        }
        other => panic!("expected updated options, got {other:?}"),
    };
    assert_eq!(updated.model.as_deref(), Some("gpt-next"));
    assert_eq!(updated.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(updated.service_tier.as_deref(), Some("priority"));

    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "continue with the new options".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "continue with the new options"));
    let second = &told[told.find("resume t-update-options").expect("resumed")..];
    assert!(second.contains("--model gpt-next"), "{second}");
    assert!(
        second.contains("model_reasoning_effort=\"high\""),
        "{second}"
    );
    assert!(second.contains("service_tier=\"priority\""), "{second}");

    let reset = match fixture.ask(Request::UpdateSessionOptions {
        session: session.id.clone(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
    }) {
        Response::SessionOptionsApplied { session, outcome } => {
            assert_eq!(outcome, ginka_protocol::OptionOutcome::Absorbed);
            session
        }
        other => panic!("expected reset options, got {other:?}"),
    };
    assert_eq!(reset.model, None);
    assert_eq!(reset.reasoning_effort, None);
    assert_eq!(reset.service_tier, None);
    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "continue with provider defaults".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "continue with provider defaults"));
    let third = &told[told.rfind("resume t-update-options").expect("resumed")..];
    assert!(!third.contains("--model"), "{third}");
    assert!(!third.contains("model_reasoning_effort"), "{third}");
    assert!(!third.contains("service_tier"), "{third}");
}

#[test]
fn restart_required_replaces_the_session_and_hands_its_context_forward() {
    let mut fixture = Fixture::new();
    let origin = ginka_protocol::model::SessionOrigin {
        connector: "test-chat".into(),
        channel: "channel-1".into(),
        thread: "thread-1".into(),
    };
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"old-provider-thread"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let original = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "restart-codex".into(),
        prompt: "remember the original task".into(),
        model: Some("gpt-old".into()),
        reasoning_effort: Some("low".into()),
        service_tier: None,
        account: None,
        access_mode: None,
        origin: Some(origin.clone()),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert!(matches!(
        fixture.settle(&original.id),
        SessionState::Idle | SessionState::Finished
    ));

    let replacement = match fixture.ask(Request::UpdateSessionOptions {
        session: original.id.clone(),
        model: Some("gpt-next".into()),
        reasoning_effort: Some("high".into()),
        service_tier: Some("priority".into()),
    }) {
        Response::SessionOptionsApplied { session, outcome } => {
            assert_eq!(outcome, ginka_protocol::OptionOutcome::RestartRequired);
            session
        }
        other => panic!("expected a replacement session, got {other:?}"),
    };
    assert_ne!(replacement.id, original.id);
    assert_eq!(replacement.vendor_session_id, None);
    assert_eq!(replacement.model.as_deref(), Some("gpt-next"));
    assert_eq!(replacement.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(replacement.service_tier.as_deref(), Some("priority"));
    let active = match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: Some(origin),
    }) {
        Response::Sessions { sessions } => sessions,
        other => panic!("expected sessions, got {other:?}"),
    };
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, replacement.id);

    fixture.ask(Request::SendMessage {
        session: replacement.id.clone(),
        text: "continue after replacement".into(),
    });
    let told = spoken(&fixture.wait_for_said(&replacement.id, "continue after replacement"));
    assert!(!told.contains("resume old-provider-thread"), "{told}");
    assert!(told.contains("remember the original task"), "{told}");
    assert!(told.contains("continue after replacement"), "{told}");
    assert!(told.contains("--model gpt-next"), "{told}");
}

#[test]
fn every_agent_is_handed_ginkas_bridge_and_the_servers_the_user_listed() {
    // Rule 3's third client is only real if the agent is told about it.
    // The settings file names one more server, and it arrives the same way.
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let paths = Paths::with_root(home.path().join("state"));
    paths.ensure().unwrap();
    std::fs::write(
        paths.daemon_settings(),
        r#"{"tools": {"servers": {"docs": {"command": "npx", "args": ["-y", "docs-mcp"]}}}}"#,
    )
    .unwrap();
    let script = work.path().join("agent-script.txt");
    std::fs::write(
        &script,
        [
            r#"{"type":"thread.started","thread_id":"t"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let mut drivers = Registry::empty();
    drivers.insert(Arc::new(
        ginka_core::driver::codex::CodexDriver::with_program(FAKE_AGENT)
            .with_exec()
            .with_env("GINKA_FAKE_AGENT_SCRIPT", script.to_string_lossy()),
    ));
    let mut service = Service::new(
        paths.clone(),
        db::open_in_memory().unwrap(),
        Arc::new(Recorder::default()),
    )
    .with_drivers(drivers)
    .with_cli("/opt/ginka/bin/ginka");
    let root = work.path().join("comet");
    support::repository(&root);
    service
        .handle(Request::AddProject {
            path: root,
            label: None,
        })
        .unwrap();
    let workspace = match service
        .handle(Request::CreateWorkspace {
            project: ProjectName("comet".into()),
            branch: "harbor".into(),
            base: None,
        })
        .unwrap()
    {
        Response::Workspace { workspace } => workspace.id(),
        other => panic!("expected a workspace, got {other:?}"),
    };
    let session = match service
        .handle(Request::StartSession {
            workspace,
            agent: "codex".into(),
            prompt: "hello".into(),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            account: None,
            access_mode: None,
            origin: None,
        })
        .unwrap()
    {
        Response::Session { session } => session.id,
        other => panic!("expected a session, got {other:?}"),
    };

    let deadline = Instant::now() + Duration::from_secs(30);
    let told = loop {
        let transcript = match service
            .handle(Request::SessionTranscript {
                session: session.clone(),
                after: None,
                limit: None,
            })
            .unwrap()
        {
            Response::Transcript { entries } => entries
                .into_iter()
                .map(|entry| entry.payload)
                .collect::<Vec<_>>(),
            other => panic!("expected a transcript, got {other:?}"),
        };
        let told = spoken(&transcript);
        if told.contains("hello") {
            break told;
        }
        assert!(
            Instant::now() < deadline,
            "the agent never ran: {transcript:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        told.contains(r#"mcp_servers.ginka.command="/opt/ginka/bin/ginka""#),
        "{told}"
    );
    assert!(told.contains("mcp_servers.ginka.args=[\"mcp\"]"), "{told}");
    assert!(
        told.contains(&format!(
            "mcp_servers.ginka.env={{GINKA_HOME=\"{}\",GINKA_SESSION=\"{}\"}}",
            paths.root().display(),
            session
        )),
        "the bridge is pointed at this daemon's state and told its session: {told}"
    );
    assert!(told.contains(r#"mcp_servers.docs.command="npx""#), "{told}");
}

#[test]
fn a_fork_onto_an_agent_this_build_does_not_have_is_refused() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        "hello",
    );
    fixture.settle(&session);
    let error = fixture
        .service
        .handle(Request::ForkSession {
            session,
            after: None,
            agent: Some("hal".into()),
            model: None,
            account: None,
        })
        .unwrap_err();
    assert!(error.message.contains("hal"), "{}", error.message);
}

#[test]
fn a_transcript_can_be_searched_for_what_was_said() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"the tokenizer drops the last token"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        ]
        .join("\n"),
        "look into the parser",
    );
    fixture.settle(&session);

    match fixture.ask(Request::SearchSessions {
        workspace: None,
        query: "tokenizer".into(),
        limit: None,
    }) {
        Response::SessionMatches { matches } => {
            let found = matches.first().expect("the agent said it");
            assert_eq!(found.session, session);
            assert!(
                found.excerpt.contains("tokenizer"),
                "the excerpt is what was said, not the json it is stored in: {}",
                found.excerpt
            );
            assert!(found.seq > 0);
        }
        other => panic!("expected matches, got {other:?}"),
    }

    // And the user's own words are searchable too.
    match fixture.ask(Request::SearchSessions {
        workspace: Some(fixture.workspace.clone()),
        query: "look into".into(),
        limit: None,
    }) {
        Response::SessionMatches { matches } => assert!(!matches.is_empty()),
        other => panic!("expected matches, got {other:?}"),
    }

    // A query that matches nothing is an empty answer, not an error.
    match fixture.ask(Request::SearchSessions {
        workspace: None,
        query: "nothing said this".into(),
        limit: None,
    }) {
        Response::SessionMatches { matches } => assert!(matches.is_empty()),
        other => panic!("expected matches, got {other:?}"),
    }
}

#[test]
fn what_a_turn_cost_is_kept_rather_than_watched_and_forgotten() {
    // Every driver already reports it; until it was stored, the only place it
    // existed was a view model that a window closing threw away.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v","total_cost_usd":0.042,"usage":{"input_tokens":1200,"output_tokens":300,"cache_read_input_tokens":900}}"#,
        ]
        .join("\n"),
        "count this",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    match fixture.ask(Request::Usage {
        days: Some(30),
        models: Vec::new(),
    }) {
        Response::Usage {
            by_day,
            by_agent,
            by_account,
            plans,
            ..
        } => {
            let day = by_day.first().expect("it happened today");
            assert_eq!(day.totals.input_tokens, 1200);
            assert_eq!(day.totals.output_tokens, 300);
            assert_eq!(day.totals.cache_read_tokens, 900);
            assert_eq!(day.totals.cost_usd, Some(0.042));

            let agent = by_agent
                .iter()
                .find(|row| row.label == "claude")
                .expect("filed against the agent that ran it");
            assert_eq!(agent.totals.input_tokens, 1200);

            // Nothing chose a login, so the provider's default paid for it.
            let account = by_account
                .iter()
                .find(|row| row.label == "claude")
                .expect("filed against the login that paid for it");
            assert_eq!(account.totals.input_tokens, 1200);
            assert!(plans.is_empty(), "the fake agent reports no windows");
        }
        other => panic!("expected usage, got {other:?}"),
    }
}

#[test]
fn a_review_goes_back_to_the_agent_as_one_message() {
    // M3's whole point: read the diff, mark what is wrong, and let the agent
    // fix it — rather than re-prompting from scratch and throwing away the
    // reading.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        ]
        .join("\n"),
        "write the parser",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    for (path, line, text) in [
        ("src/main.rs", Some(12), "this unwrap can panic"),
        ("src/main.rs", Some(48), "same here"),
        ("README.md", None, "out of date"),
    ] {
        fixture.ask(Request::AddReviewComment {
            workspace: fixture.workspace.clone(),
            path: path.into(),
            line,
            end_line: None,
            side: ginka_protocol::DiffSide::New,
            text: text.into(),
        });
    }

    match fixture.ask(Request::ListReviewComments {
        workspace: fixture.workspace.clone(),
    }) {
        Response::ReviewComments { comments } => assert_eq!(comments.len(), 3),
        other => panic!("expected comments, got {other:?}"),
    }

    fixture.ask(Request::SendReviewComments {
        workspace: fixture.workspace.clone(),
        session: session.clone(),
    });

    // One message, carrying every comment, in reading order.
    let sent: Vec<String> = fixture
        .transcript(&session)
        .into_iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text),
            _ => None,
        })
        .collect();
    let batch = sent.last().expect("the review was sent");
    assert!(
        batch.contains("src/main.rs:12 — this unwrap can panic"),
        "{batch}"
    );
    assert!(batch.contains("src/main.rs:48 — same here"), "{batch}");
    assert!(batch.contains("README.md — out of date"), "{batch}");
    assert_eq!(sent.len(), 2, "one message, not one per comment: {sent:?}");

    // And the batch is spent.
    match fixture.ask(Request::ListReviewComments {
        workspace: fixture.workspace.clone(),
    }) {
        Response::ReviewComments { comments } => assert!(comments.is_empty()),
        other => panic!("expected comments, got {other:?}"),
    }
}

#[test]
fn sending_a_review_with_nothing_in_it_says_so() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        "nothing to review",
    );
    fixture.settle(&session);

    let error = fixture
        .service
        .handle(Request::SendReviewComments {
            workspace: fixture.workspace.clone(),
            session,
        })
        .expect_err("there is nothing to send");
    assert!(error.message.contains("no comments"), "{}", error.message);
}

#[test]
fn starting_a_session_in_a_workspace_that_does_not_exist_is_not_found() {
    let mut fixture = Fixture::new();
    let error = fixture
        .service
        .handle(Request::StartSession {
            workspace: WorkspaceId("comet/absent".into()),
            agent: "claude".into(),
            prompt: "hello".into(),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            account: None,
            access_mode: None,
            origin: None,
        })
        .expect_err("there is no such workspace");
    assert_eq!(error.code, "not_found");
}

#[test]
fn asking_for_an_agent_this_build_does_not_have_names_the_ones_it_does() {
    let mut fixture = Fixture::new();
    let error = fixture
        .service
        .handle(Request::StartSession {
            workspace: fixture.workspace.clone(),
            agent: "telepath".into(),
            prompt: "hello".into(),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            account: None,
            access_mode: None,
            origin: None,
        })
        .expect_err("there is no such agent");
    assert_eq!(error.code, "not_found");
    assert!(error.message.contains("claude"), "{}", error.message);
}

#[test]
fn every_turn_leaves_a_checkpoint_the_workspace_can_be_rewound_to() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"renamed the parser"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        ]
        .join("\n"),
        "rename the parser",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let checkpoints = fixture.checkpoints();
    assert_eq!(
        checkpoints.len(),
        2,
        "one before the agent started and one at the turn boundary: {checkpoints:?}"
    );
    assert!(
        checkpoints
            .iter()
            .any(|point| point.turn == 0 && point.label.starts_with("before: rename the parser")),
        "there has to be a state from before the agent touched anything: {checkpoints:?}"
    );
    assert!(
        checkpoints
            .iter()
            .any(|point| point.turn == 1 && point.label == "renamed the parser"),
        "a checkpoint is labelled with what the agent said: {checkpoints:?}"
    );
}

#[test]
fn restoring_a_checkpoint_rewinds_the_worktree_and_keeps_what_it_replaced() {
    let mut fixture = Fixture::new();
    let path = fixture.workspace_path();
    std::fs::write(path.join("README.md"), "the good version\n").unwrap();

    let session = fixture.start(
        &[r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#].join("\n"),
        "leave it alone",
    );
    fixture.settle(&session);

    // Whatever happened next was a mistake.
    std::fs::write(path.join("README.md"), "the bad version\n").unwrap();
    std::fs::write(path.join("regret.txt"), "should not survive\n").unwrap();

    let before_the_agent = fixture
        .checkpoints()
        .into_iter()
        .find(|point| point.turn == 0)
        .expect("the pre-flight checkpoint");
    fixture
        .service
        .handle(Request::RestoreCheckpoint {
            checkpoint: before_the_agent.id.clone(),
        })
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "the good version\n"
    );
    assert!(!path.join("regret.txt").exists());
    assert!(
        fixture
            .checkpoints()
            .iter()
            .any(|point| point.label.starts_with("before restoring:")),
        "the state a rewind replaced has to be reachable too"
    );
}

#[test]
fn restoring_a_checkpoint_that_does_not_exist_is_not_found() {
    let mut fixture = Fixture::new();
    let error = fixture
        .service
        .handle(Request::RestoreCheckpoint {
            checkpoint: ginka_protocol::CheckpointId("absent".into()),
        })
        .expect_err("there is no such checkpoint");
    assert_eq!(error.code, "not_found");
}

/// A real driver turn held open while the fixture changes its worktree.
fn undo_test_turn(fixture: &mut Fixture) -> ginka_protocol::model::Checkpoint {
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"undo-vendor"}"#,
            "#read",
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"undo-vendor"}"#,
        ]
        .join("\n"),
        "change files",
    );
    let path = fixture.workspace_path();
    // The start snapshot must already exist when spawning returns, even if
    // the vendor has not emitted anything or reached Running yet.
    std::fs::write(path.join("README.md"), "agent version\n").unwrap();
    std::fs::write(path.join("agent.txt"), "agent addition\n").unwrap();
    support::git(&path, &["add", "."]);
    fixture.wait_for_state(&session, SessionState::Running);
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "finish".into(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    fixture
        .checkpoints()
        .into_iter()
        .find(|point| point.session == session && point.turn == 1)
        .expect("the completed turn has a checkpoint")
}

#[test]
fn turn_undo_survives_restart_preserves_staging_and_retains_a_recovery_checkpoint() {
    let mut fixture = Fixture::new();
    let path = fixture.workspace_path();
    let head = support::git(&path, &["rev-parse", "HEAD"]);
    std::fs::write(path.join("README.md"), "staged draft\n").unwrap();
    support::git(&path, &["add", "README.md"]);
    std::fs::write(path.join("README.md"), "working draft\n").unwrap();
    std::fs::write(path.join("notes.txt"), "untracked draft\n").unwrap();
    let completed = undo_test_turn(&mut fixture);
    assert!(completed.can_undo);
    fixture.restart();
    assert!(matches!(
        fixture
            .service
            .handle(Request::UndoTurn {
                checkpoint: completed.id.clone(),
            })
            .unwrap(),
        Response::Ack
    ));
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "working draft\n"
    );
    assert_eq!(support::git(&path, &["show", ":README.md"]), "staged draft");
    assert_eq!(
        std::fs::read_to_string(path.join("notes.txt")).unwrap(),
        "untracked draft\n"
    );
    assert!(!path.join("agent.txt").exists());
    assert_eq!(support::git(&path, &["rev-parse", "HEAD"]), head);
    let checkpoints = fixture.checkpoints();
    assert!(
        !checkpoints
            .iter()
            .find(|point| point.id == completed.id)
            .unwrap()
            .can_undo
    );
    let recovery = checkpoints
        .iter()
        .find(|point| point.label.starts_with("before undoing:"))
        .expect("the replaced files remain reachable");
    assert!(!recovery.can_undo);
    assert_eq!(
        support::git(&path, &["show", &format!("{}:README.md", recovery.commit)]),
        "agent version"
    );
    assert!(
        fixture
            .service
            .handle(Request::UndoTurn {
                checkpoint: completed.id
            })
            .is_err()
    );
}

#[test]
fn turn_undo_refuses_later_edits_and_checkpoints_without_evidence() {
    let mut fixture = Fixture::new();
    let completed = undo_test_turn(&mut fixture);
    let path = fixture.workspace_path();
    std::fs::write(path.join("README.md"), "later hand edit\n").unwrap();
    let error = fixture
        .service
        .handle(Request::UndoTurn {
            checkpoint: completed.id.clone(),
        })
        .unwrap_err();
    assert!(error.message.contains("files changed"), "{error:?}");
    assert_eq!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "later hand edit\n"
    );
    assert!(
        fixture
            .checkpoints()
            .iter()
            .find(|point| point.id == completed.id)
            .unwrap()
            .can_undo
    );
    let preflight = fixture
        .checkpoints()
        .into_iter()
        .find(|point| point.turn == 0)
        .unwrap();
    assert!(
        fixture
            .service
            .handle(Request::UndoTurn {
                checkpoint: preflight.id
            })
            .unwrap_err()
            .message
            .contains("no supported turn undo evidence")
    );
    assert_eq!(
        fixture
            .service
            .handle(Request::UndoTurn {
                checkpoint: ginka_protocol::CheckpointId("absent".into()),
            })
            .unwrap_err()
            .code,
        "not_found"
    );
}

#[test]
fn turn_undo_excludes_agents_in_overlapping_folders_but_allows_sibling_worktrees() {
    let mut fixture = Fixture::new();
    let completed = undo_test_turn(&mut fixture);
    let target = fixture.workspace.clone();
    let parent_project = match fixture
        .service
        .handle(Request::AddProject {
            path: fixture.paths.worktrees(),
            label: Some("parent".into()),
        })
        .unwrap()
    {
        Response::Project { project } => project.name,
        other => panic!("expected project, got {other:?}"),
    };
    let parent = match fixture
        .service
        .handle(Request::ListWorkspaces { project: None })
        .unwrap()
    {
        Response::Workspaces { workspaces } => workspaces
            .into_iter()
            .find(|workspace| workspace.worktree.project == parent_project)
            .unwrap()
            .id(),
        other => panic!("expected workspaces, got {other:?}"),
    };
    fixture.workspace = parent;
    let running = fixture.start("#read", "work in the parent folder");
    let error = fixture
        .service
        .handle(Request::UndoTurn {
            checkpoint: completed.id.clone(),
        })
        .unwrap_err();
    assert!(error.message.contains("running"), "{error:?}");
    fixture
        .service
        .handle(Request::CancelSession {
            session: running.clone(),
        })
        .unwrap();
    fixture.settle(&running);
    let sibling = match fixture
        .service
        .handle(Request::CreateWorkspace {
            project: ProjectName("comet".into()),
            branch: "sibling".into(),
            base: None,
        })
        .unwrap()
    {
        Response::Workspace { workspace } => workspace.id(),
        other => panic!("expected workspace, got {other:?}"),
    };
    fixture.workspace = sibling;
    let running = fixture.start("#read", "work in an independent sibling");
    fixture
        .service
        .handle(Request::UndoTurn {
            checkpoint: completed.id,
        })
        .unwrap();
    assert!(matches!(
        fixture.state(&running),
        SessionState::Starting | SessionState::Running
    ));
    fixture
        .service
        .handle(Request::CancelSession {
            session: running.clone(),
        })
        .unwrap();
    fixture.settle(&running);
    fixture.workspace = target;
    assert!(!fixture.workspace_path().join("agent.txt").exists());
}

#[test]
fn a_fan_out_asks_the_same_question_in_a_worktree_each() {
    // Orca's idea: a task with more than one reasonable approach is worth
    // trying more than once, and the attempts must not tread on each other.
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"on it","session_id":"vendor-1"}"#,
        ]
        .join("\n"),
    )
    .unwrap();

    let (started, failed) = match fixture
        .service
        .handle(Request::FanOut {
            project: ProjectName("comet".into()),
            branch_prefix: "attempt".into(),
            base: None,
            prompt: "make it faster".into(),
            attempts: vec![
                ginka_protocol::rpc::Attempt {
                    agent: "claude".into(),
                    model: None,
                    account: None,
                },
                ginka_protocol::rpc::Attempt {
                    agent: "claude".into(),
                    model: None,
                    account: None,
                },
                // A driver this build does not have: the arm fails and the
                // others carry on.
                ginka_protocol::rpc::Attempt {
                    agent: "no-such-agent".into(),
                    model: None,
                    account: None,
                },
            ],
        })
        .unwrap()
    {
        Response::FannedOut { started, failed } => (started, failed),
        other => panic!("expected a fan-out, got {other:?}"),
    };

    assert_eq!(started.len(), 2, "two arms started: {failed:?}");
    assert_eq!(failed.len(), 1, "{failed:?}");
    let workspaces: Vec<String> = started
        .iter()
        .map(|session| session.workspace.0.clone())
        .collect();
    assert_eq!(
        workspaces,
        vec!["comet/attempt-1", "comet/attempt-2"],
        "one worktree each, named in order"
    );

    for session in &started {
        assert_eq!(
            fixture.settle(&session.id),
            SessionState::Finished,
            "every arm runs its own agent"
        );
    }
}

#[test]
fn an_attachment_reaches_the_agent_as_a_path_it_can_open() {
    // The user attaches a file and mentions it; the agent gets somewhere to
    // read, because that is what an agent can act on (§3.3 N6).
    use base64::Engine as _;
    let mut fixture = Fixture::new();
    let attachment = match fixture
        .service
        .handle(Request::UploadAttachment {
            name: "notes.md".into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(b"# hello"),
        })
        .unwrap()
    {
        Response::Attachment { attachment } => attachment,
        other => panic!("expected an attachment, got {other:?}"),
    };

    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"{prompt}"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
        &format!("summarise {}", attachment.reference),
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let echoed = format!("{:?}", fixture.transcript(&session));
    assert!(
        echoed.contains("attachments/"),
        "the agent was handed a path, not a reference: {echoed}"
    );
}

#[test]
fn recorded_browser_evidence_reaches_the_agent_intact() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut fixture = Fixture::new();
    let mut clip = ginka_core::repro::Recording::new("http://localhost:3000/cart").unwrap();
    // A minimal frame header is enough for the packet and transport checks.
    let jpeg = STANDARD.encode([255, 216, 255, 192, 0, 7, 8, 0, 20, 0, 10, 255, 217]);
    assert!(clip.frame(0, &jpeg));
    clip.action(
        25,
        &serde_json::json!({"action":"click","target":"#plus","x":10,"y":5}),
    );
    let files = clip.export(300);
    let mut prompt = String::from("Reproduce the cart bug.");
    for (name, bytes) in &files {
        let Response::Attachment { attachment } = fixture
            .service
            .handle(Request::UploadAttachment {
                name: name.clone(),
                data_base64: STANDARD.encode(bytes),
            })
            .unwrap()
        else {
            panic!("failed to upload {name}")
        };
        prompt.push_str(&format!(" [{}]({})", attachment.name, attachment.reference));
    }
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"{prompt}"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
        &prompt,
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let echoed = format!("{:?}", fixture.transcript(&session));
    let paths = ginka_core::attachment::mentioned(&echoed, &fixture.paths.attachments());
    assert_eq!(paths.len(), 4);
    for (path, (name, bytes)) in paths.iter().zip(files) {
        assert_eq!(std::fs::read(path).unwrap(), bytes, "{name}");
    }
}

#[test]
fn a_follow_up_reaches_the_turn_that_is_already_running() {
    // Steering, and the reason the composer does not simply hold everything
    // until the agent stops: on a transport that can take a message mid-turn,
    // "stop, retype, resend" is friction with nothing behind it (§3.3 N1).
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[first:{prompt}]"}]}}"#,
            "#read",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[steered:{stdin}]"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
        ]
        .join("\n"),
        "first",
    );

    // While the turn is still going: the script is blocked on `#read`.
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "actually, use serde_json".into(),
        })
        .unwrap();

    let settled = fixture.settle(&session);
    let transcript = fixture.transcript(&session);
    let spoken = format!("{transcript:?}");
    assert_eq!(settled, SessionState::Finished, "{spoken}");

    assert!(
        spoken.contains("actually, use serde_json"),
        "the steered message never reached the agent: {spoken}"
    );
    assert!(
        spoken.contains("[first:first]"),
        "the turn it was steered into is the one that was running: {spoken}"
    );

    let turns = transcript
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                TranscriptPayload::Agent {
                    event: AgentEvent::TurnEnd { .. }
                }
            )
        })
        .count();
    assert_eq!(turns, 1, "steering does not open a second turn: {spoken}");
}

#[test]
fn a_steered_message_is_in_the_transcript_like_any_other() {
    // The reader has to see what they sent, whichever way it was delivered.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-2"}"#,
            "#read",
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-2"}"#,
        ]
        .join("\n"),
        "first",
    );
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "and the changelog".into(),
        })
        .unwrap();
    fixture.settle(&session);

    let users: Vec<String> = fixture
        .transcript(&session)
        .into_iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["first", "and the changelog"]);
}

#[test]
fn a_called_skill_reaches_the_agent_and_the_transcript_keeps_what_was_typed() {
    let mut fixture = Fixture::new();
    let home = fixture._home.path().join("person");
    let skill = home.join(".claude/skills/ship");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: ship\n---\nTag the release.",
    )
    .unwrap();
    fixture.restart_with(|service| service.with_skills_home(home));

    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-3"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[first:{prompt}]"}]}}"#,
            "#read",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{stdin_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-3"}"#,
        ]
        .join("\n"),
        "$ship to staging",
    );
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "now $ship for $5".into(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let transcript = fixture.transcript(&session);
    let spoken = format!("{transcript:?}");
    assert!(spoken.contains("[first:/ship to staging]"), "{spoken}");
    assert!(spoken.contains("Tag the release."), "{spoken}");
    let typed: Vec<&str> = transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(typed, ["$ship to staging", "now $ship for $5"]);
}

// ---------------------------------------------------------------------------
// Accounts: several logins per provider (`docs/accounts.md`).

impl Fixture {
    /// Everything the agent said in a session, joined.
    fn text_of(&mut self, id: &SessionId) -> String {
        self.transcript(id)
            .into_iter()
            .filter_map(|payload| match payload {
                TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta { text },
                } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

fn accounts_of(fixture: &mut Fixture) -> Vec<ginka_protocol::model::Account> {
    match fixture.ask(Request::Accounts) {
        Response::Accounts { accounts } => accounts,
        other => panic!("expected accounts, got {other:?}"),
    }
}

#[test]
fn a_session_on_a_named_account_runs_with_that_accounts_directory() {
    let mut fixture = Fixture::new();
    let added = fixture.ask(Request::AddAccount {
        id: ginka_protocol::AccountId("claude-work".into()),
        provider: ginka_protocol::ProviderKind::Claude,
        label: "Work".into(),
        home: None,
        isolated: false,
    });
    let Response::Account { account } = added else {
        panic!("expected the account, got {added:?}");
    };
    let home = account
        .home
        .clone()
        .expect("a named account has a directory");
    assert!(home.is_dir(), "created for the vendor to sign into");
    assert!(
        fixture
            .recorder
            .all()
            .contains(&DaemonEvent::AccountsChanged)
    );
    fixture.ask(Request::SelectAccount {
        id: ginka_protocol::AccountId("claude-work".into()),
    });
    let accounts = accounts_of(&mut fixture);
    assert!(
        accounts
            .iter()
            .any(|account| { account.id.0 == "claude-work" && account.active })
    );
    assert!(
        accounts
            .iter()
            .any(|account| { account.id.0 == "claude" && !account.active })
    );

    // The agent says what it was given; the script is the same for both.
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"v"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"home={env:CLAUDE_CONFIG_DIR}"}]},"session_id":"v"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v","usage":{"input_tokens":7,"output_tokens":1}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let on_work = match fixture.service.handle(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "claude".into(),
        prompt: "where are you".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: None,
        origin: None,
    }) {
        Ok(Response::Session { session }) => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(on_work.account.0, "claude-work");
    assert_eq!(fixture.settle(&on_work.id), SessionState::Finished);
    let said = fixture.text_of(&on_work.id);
    assert!(
        said.contains(&format!("home={}", home.display())),
        "the account's directory reached the agent: {said}"
    );

    // Switching changes the default for new conversations. The existing
    // record stays on the account that owns its vendor thread.
    fixture.ask(Request::SelectAccount {
        id: ginka_protocol::AccountId("claude".into()),
    });
    let stored = match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => sessions,
        other => panic!("expected sessions, got {other:?}"),
    };
    let original = stored
        .iter()
        .find(|session| session.id == on_work.id)
        .expect("the first conversation remains listed");
    assert_eq!(original.account.0, "claude-work");

    // And the active default account points the CLI nowhere in particular:
    // its variable is not set at all.
    let on_default = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"d"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"home=[{env:CLAUDE_CONFIG_DIR}]"}]},"session_id":"d"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"d","usage":{"input_tokens":3,"output_tokens":1}}"#,
        ]
        .join("\n"),
        "where are you now",
    );
    assert_eq!(fixture.settle(&on_default), SessionState::Finished);
    assert!(fixture.text_of(&on_default).contains("home=[]"));
    let stored = match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => sessions,
        other => panic!("expected sessions, got {other:?}"),
    };
    let default = stored
        .iter()
        .find(|session| session.id == on_default)
        .unwrap();
    assert_eq!(default.account.0, "claude", "the provider's own id");

    // The cost is filed against the login that paid it.
    match fixture.ask(Request::Usage {
        days: Some(30),
        models: Vec::new(),
    }) {
        Response::Usage { by_account, .. } => {
            let work = by_account
                .iter()
                .find(|row| row.label == "claude-work")
                .expect("the work login paid for its turn");
            assert_eq!(work.totals.input_tokens, 7);
        }
        other => panic!("expected usage, got {other:?}"),
    }
}

#[test]
fn a_login_of_one_provider_cannot_run_another_providers_agent() {
    let mut fixture = Fixture::new();
    fixture.ask(Request::AddAccount {
        id: ginka_protocol::AccountId("codex-work".into()),
        provider: ginka_protocol::ProviderKind::Codex,
        label: "Work".into(),
        home: None,
        isolated: false,
    });
    let refused = fixture.service.handle(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "claude".into(),
        prompt: "hello".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: Some(ginka_protocol::AccountId("codex-work".into())),
        access_mode: None,
        origin: None,
    });
    let error = refused.expect_err("a codex login is not a claude one");
    assert!(error.message.contains("codex"), "{}", error.message);

    let unknown = fixture.service.handle(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "claude".into(),
        prompt: "hello".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: Some(ginka_protocol::AccountId("nonesuch".into())),
        access_mode: None,
        origin: None,
    });
    assert!(unknown.is_err());
    // Nothing was started for either.
    match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => assert!(sessions.is_empty()),
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn the_defaults_are_always_listed_and_a_named_account_can_be_forgotten() {
    let mut fixture = Fixture::new();
    let ids = |accounts: &[ginka_protocol::model::Account]| {
        accounts
            .iter()
            .map(|account| account.id.0.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&accounts_of(&mut fixture)),
        vec![
            "claude", "codex", "gemini", "opencode", "copilot", "grok", "kimi", "qwen", "ginka"
        ]
    );

    fixture.ask(Request::AddAccount {
        id: ginka_protocol::AccountId("codex-work".into()),
        provider: ginka_protocol::ProviderKind::Codex,
        label: "Work".into(),
        home: None,
        isolated: false,
    });
    let accounts = accounts_of(&mut fixture);
    assert_eq!(
        ids(&accounts),
        vec![
            "claude",
            "codex",
            "codex-work",
            "gemini",
            "opencode",
            "copilot",
            "grok",
            "kimi",
            "qwen",
            "ginka"
        ]
    );
    let work = &accounts[2];
    assert_eq!(work.label, "Work");
    assert!(!work.is_default);
    let login = work.login.as_ref().expect("codex has a sign-in command");
    assert_eq!(login.args, vec!["login"]);
    assert_eq!(login.env[0].0, "CODEX_HOME");

    fixture.ask(Request::SelectAccount {
        id: ginka_protocol::AccountId("codex-work".into()),
    });
    assert!(
        accounts_of(&mut fixture)
            .iter()
            .any(|account| account.id.0 == "codex-work" && account.active)
    );

    // Ids are slugs and never a provider's own.
    assert!(
        fixture
            .service
            .handle(Request::AddAccount {
                id: ginka_protocol::AccountId("claude".into()),
                provider: ginka_protocol::ProviderKind::Claude,
                label: "Again".into(),
                home: None,
                isolated: false,
            })
            .is_err()
    );
    assert!(
        fixture
            .service
            .handle(Request::RemoveAccount {
                id: ginka_protocol::AccountId("claude".into()),
                delete_home: false,
            })
            .is_err()
    );

    let home = work.home.clone().unwrap();
    fixture.ask(Request::RemoveAccount {
        id: ginka_protocol::AccountId("codex-work".into()),
        delete_home: false,
    });
    assert_eq!(
        ids(&accounts_of(&mut fixture)),
        vec![
            "claude", "codex", "gemini", "opencode", "copilot", "grok", "kimi", "qwen", "ginka"
        ]
    );
    assert!(
        accounts_of(&mut fixture)
            .iter()
            .any(|account| account.id.0 == "codex" && account.active)
    );
    assert!(home.is_dir(), "the vendor's login is kept unless asked");

    // And what was written survives a daemon: it is in the settings file.
    let settings: ginka_core::settings::DaemonSettings =
        ginka_core::settings::load(&fixture.service.paths().daemon_settings());
    assert!(settings.accounts.is_empty());
    assert!(settings.active_accounts.is_empty());
}

#[test]
fn the_windows_a_turn_reports_are_kept_per_account_and_pushed() {
    let mut fixture = Fixture::new();
    // The older Codex stream, which carries the account's windows beside the
    // token counts.
    let session = fixture.start_with(
        "codex",
        &[
            r#"{"id":"0","msg":{"type":"session_configured","session_id":"c1"}}"#,
            r#"{"id":"1","msg":{"type":"agent_message","message":"Hello"}}"#,
            r#"{"id":"2","msg":{"type":"token_count","info":{"total_token_usage":{"input_tokens":5,"output_tokens":1}},"rate_limits":{"primary":{"used_percent":92,"window_minutes":300,"resets_at":1900000000},"secondary":{"used_percent":40,"window_minutes":10080,"resets_at":1900600000}}}}"#,
            r#"{"id":"3","msg":{"type":"task_complete","last_agent_message":"Hello"}}"#,
        ]
        .join("\n"),
        "how much is left",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let pushed = fixture
        .recorder
        .all()
        .into_iter()
        .find_map(|event| match event {
            DaemonEvent::PlanUsageChanged { snapshot } => Some(snapshot),
            _ => None,
        })
        .expect("the gauge moved, and every client was told");
    assert_eq!(pushed.account.0, "codex");
    assert_eq!(pushed.source, ginka_protocol::model::PlanSource::Reported);
    assert_eq!(
        pushed.usage.tightest().map(|window| window.label.as_str()),
        Some("5h")
    );

    match fixture.ask(Request::Usage {
        days: Some(30),
        models: Vec::new(),
    }) {
        Response::Usage { plans, .. } => {
            assert_eq!(plans, vec![pushed]);
        }
        other => panic!("expected usage, got {other:?}"),
    }
    // A gauge is not conversation: the transcript does not carry it.
    assert!(!fixture.transcript(&session).iter().any(|payload| matches!(
        payload,
        TranscriptPayload::Agent {
            event: AgentEvent::PlanUsage { .. }
        }
    )));
}

/// A Codex session that is busy long enough to queue behind, with two
/// follow-ups waiting.
fn busy_codex_with_two_queued(fixture: &mut Fixture) -> SessionId {
    let session = fixture.start_with(
        "codex",
        &[
            r#"{"type":"thread.started","thread_id":"vendor-p"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":"[turn:{args}]"}}"#,
            "#sleep 1500",
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
        "first",
    );
    for text in ["second", "third"] {
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: text.into(),
        });
    }
    session
}

fn queue_of(fixture: &mut Fixture, session: &SessionId) -> (Vec<String>, bool) {
    match fixture.ask(Request::QueuedMessages {
        session: session.clone(),
    }) {
        Response::QueuedMessages {
            messages, paused, ..
        } => (messages.into_iter().map(|m| m.text).collect(), paused),
        other => panic!("expected queued messages, got {other:?}"),
    }
}

fn prompts(fixture: &mut Fixture, session: &SessionId) -> Vec<String> {
    fixture
        .transcript(session)
        .into_iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// Wait until the transcript holds `count` prompts.
fn wait_for_prompts(fixture: &mut Fixture, session: &SessionId, count: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let prompts = prompts(fixture, session);
        if prompts.len() >= count {
            return prompts;
        }
        assert!(
            Instant::now() < deadline,
            "only {prompts:?} ever reached the transcript"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn stopping_a_turn_pauses_its_queue_rather_than_throwing_it_away() {
    // opencodex keeps what was queued across a Stop; Ginka keeps it too, but
    // held rather than fired — the reader stopped the agent for a reason,
    // and the next prompt starting a moment later is not what "stop" meant.
    let mut fixture = Fixture::new();
    let session = busy_codex_with_two_queued(&mut fixture);
    fixture.ask(Request::CancelSession {
        session: session.clone(),
    });
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
    assert_eq!(
        queue_of(&mut fixture, &session),
        (vec!["second".to_string(), "third".to_string()], true)
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        prompts(&mut fixture, &session),
        vec!["first"],
        "nothing fired"
    );

    // Resuming dispatches the front of the queue into an idle session.
    fixture.ask(Request::SetQueuePaused {
        session: session.clone(),
        paused: false,
    });
    let prompts = wait_for_prompts(&mut fixture, &session, 2);
    assert_eq!(prompts[1], "second");
}

#[test]
fn interrupt_and_send_stops_the_turn_and_runs_that_prompt_next() {
    // opencodex's Steer: stop the current turn and send this one now.
    let mut fixture = Fixture::new();
    let session = busy_codex_with_two_queued(&mut fixture);
    let third = match fixture.ask(Request::QueuedMessages {
        session: session.clone(),
    }) {
        Response::QueuedMessages { messages, .. } => messages[1].id,
        other => panic!("expected queued messages, got {other:?}"),
    };
    fixture.ask(Request::InterruptWithQueuedMessage {
        session: session.clone(),
        id: third,
    });
    let prompts = wait_for_prompts(&mut fixture, &session, 2);
    assert_eq!(
        prompts[..2],
        ["first", "third"],
        "the chosen prompt jumps the queue"
    );
    let (waiting, paused) = queue_of(&mut fixture, &session);
    assert!(!paused, "an interrupt is not a stop: the queue keeps going");
    assert!(
        waiting == vec!["second".to_string()] || prompts.len() >= 3,
        "the rest waits its turn: {waiting:?}"
    );
}

#[test]
fn a_queued_message_can_be_chosen_over_steering_and_the_queue_cleared() {
    // Codex CLI's Tab: queue even where the transport could take it now.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
            "#sleep 60000",
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
        "take your time",
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while spoken(&fixture.transcript(&session)).is_empty() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    fixture.ask(Request::QueueMessage {
        session: session.clone(),
        text: "later".into(),
    });
    assert_eq!(queue_of(&mut fixture, &session).0, vec!["later"]);
    assert_eq!(
        prompts(&mut fixture, &session),
        vec!["take your time"],
        "queued, not steered into the running turn"
    );
    fixture.ask(Request::ClearQueue {
        session: session.clone(),
    });
    assert!(queue_of(&mut fixture, &session).0.is_empty());
    fixture.ask(Request::CancelSession { session });
}

#[test]
fn a_queue_survives_a_daemon_restart_and_comes_back_held() {
    let mut fixture = Fixture::new();
    let session = busy_codex_with_two_queued(&mut fixture);
    fixture.ask(Request::CancelSession {
        session: session.clone(),
    });
    fixture.settle(&session);
    fixture.restart();
    assert_eq!(
        queue_of(&mut fixture, &session),
        (vec!["second".to_string(), "third".to_string()], true),
        "a restart must not fire prompts nobody is watching"
    );
    let listed = match fixture.ask(Request::ListWorkspaces { project: None }) {
        Response::Workspaces { workspaces } => workspaces,
        other => panic!("expected workspaces, got {other:?}"),
    };
    assert_eq!(
        listed
            .iter()
            .find(|summary| summary.id() == fixture.workspace)
            .map(|summary| summary.queued),
        Some(2),
        "the sidebar can say how much is waiting"
    );
}

#[test]
fn an_edited_prompt_runs_the_conversation_again_on_a_fresh_thread() {
    // MonoCode's edit-and-resend: the reader changes what they asked, and the
    // conversation goes on from there — not from the answer being replaced.
    let mut fixture = Fixture::new();
    let script = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[turn:{args}]"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-1"}"#,
    ]
    .join("\n");
    let session = fixture.start(&script, "first");
    fixture.settle(&session);
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "second".into(),
    });
    // The second turn's end, not just its prompt: a turn that has not begun
    // yet looks settled, and an edit is refused while one is running.
    fixture.wait_for(&session, |turns| turns.len() >= 2);
    fixture.settle(&session);

    let second = match fixture.ask(Request::SessionTranscript {
        session: session.clone(),
        after: None,
        limit: None,
    }) {
        Response::Transcript { entries } => entries
            .into_iter()
            .find(|entry| {
                matches!(&entry.payload, TranscriptPayload::User { text } if text == "second")
            })
            .expect("the second prompt is recorded")
            .seq,
        other => panic!("expected a transcript, got {other:?}"),
    };
    let edited = match fixture.ask(Request::EditPrompt {
        session: session.clone(),
        seq: second,
        text: "second, edited".into(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_ne!(edited.id, session, "the original conversation is kept");
    assert_eq!(
        edited.vendor_session_id, None,
        "not the thread with the old answer in it"
    );

    let prompts = wait_for_prompts(&mut fixture, &edited.id, 2);
    assert_eq!(prompts[..2], ["first", "second, edited"]);
    fixture.settle(&edited.id);
    assert!(
        !spoken(&fixture.transcript(&edited.id)).contains("resume vendor-1"),
        "the edited turn must not resume the replaced thread"
    );
    assert_eq!(
        self::prompts(&mut fixture, &session),
        vec!["first", "second"],
        "the original is untouched"
    );

    // A prompt that is not one is refused.
    assert!(
        fixture
            .service
            .handle(Request::EditPrompt {
                session: session.clone(),
                seq: second + 1,
                text: "no".into(),
            })
            .is_err()
    );
}

#[test]
fn an_acp_agent_is_prompted_once_it_has_opened_a_session_and_reloaded_after() {
    // ACP is a conversation: the prompt can only follow `session/new`'s
    // answer, which is what the driver's outbox is for.
    let mut fixture = Fixture::new();
    let session = fixture.start_with("gemini", "", "hello");
    let transcript = fixture.wait_for_said(&session, "[acp:acp-1:hello]");
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    assert!(
        transcript.iter().any(|entry| matches!(
            entry,
            TranscriptPayload::Agent {
                event: AgentEvent::TurnEnd { turn: 1 }
            }
        )),
        "{transcript:?}"
    );
    assert_eq!(
        fixture.stored(&session).vendor_session_id.as_deref(),
        Some("acp-1")
    );

    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "again".into(),
    });
    let transcript = fixture.wait_for_said(&session, "[acp:acp-1:again]");
    assert!(
        !spoken(&transcript).contains("[replayed]"),
        "a reloaded conversation is not recorded twice"
    );
}

/// The queue as it stands: each message, and whether it is with the agent.
fn waiting(fixture: &mut Fixture, session: &SessionId) -> Vec<(u64, String, bool)> {
    match fixture.ask(Request::QueuedMessages {
        session: session.clone(),
    }) {
        Response::QueuedMessages { messages, .. } => messages
            .into_iter()
            .map(|message| (message.id, message.text, message.sent))
            .collect(),
        other => panic!("expected queued messages, got {other:?}"),
    }
}

/// Wait for the agent to say `text` in a turn that goes on.
fn wait_while_running(fixture: &mut Fixture, session: &SessionId, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !spoken(&fixture.transcript(session)).contains(text) {
        assert!(Instant::now() < deadline, "the agent never said {text}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The user's messages and what the agent said, in the transcript's order.
fn exchange(transcript: &[TranscriptPayload]) -> Vec<String> {
    transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(format!("you: {text}")),
            TranscriptPayload::Agent {
                event: AgentEvent::TextDelta { text },
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_the_model_was_given_joins_the_turn_where_it_read_it() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with("ginka", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[acp:acp-1:wait for more]");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "unanswered".into(),
    });
    let rows = waiting(&mut fixture, &session);
    assert_eq!(rows[0].1, "unanswered");
    assert!(rows[0].2, "it is with the agent");
    for request in [
        Request::EditQueuedMessage {
            session: session.clone(),
            id: rows[0].0,
            text: "other".into(),
        },
        Request::RemoveQueuedMessage {
            session: session.clone(),
            id: rows[0].0,
        },
        Request::SendQueuedMessageNow {
            session: session.clone(),
            id: rows[0].0,
        },
    ] {
        assert!(fixture.service.handle(request).is_err(), "already sent");
    }
    fixture.ask(Request::ClearQueue {
        session: session.clone(),
    });
    assert_eq!(waiting(&mut fixture, &session).len(), 1);

    // One that was queued can be sent along too.
    fixture.ask(Request::QueueMessage {
        session: session.clone(),
        text: "go on".into(),
    });
    let rows = waiting(&mut fixture, &session);
    assert!(!rows[1].2, "only queued");
    fixture.ask(Request::SendQueuedMessageNow {
        session: session.clone(),
        id: rows[1].0,
    });
    // The turn ended with the first message unread, so that is the next turn.
    let transcript = fixture.wait_for_said(&session, "[acp:acp-1:unanswered]");
    assert_eq!(
        exchange(&transcript),
        [
            "you: wait for more",
            "[acp:acp-1:wait for more]",
            "you: go on",
            "[steered:go on]",
            "you: unanswered",
            "[acp:acp-1:unanswered]",
        ]
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    assert!(waiting(&mut fixture, &session).is_empty());
}

#[test]
fn a_message_that_came_too_late_for_the_turn_is_the_next_one() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with("ginka", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[acp:acp-1:wait for more]");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "too late".into(),
    });
    let transcript = fixture.wait_for_said(&session, "[acp:acp-1:too late]");
    assert_eq!(
        exchange(&transcript)[2..],
        ["you: too late", "[acp:acp-1:too late]"],
        "said once"
    );
}

#[test]
fn stopping_the_turn_keeps_a_message_the_model_has_not_read() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with("ginka", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[acp:acp-1:wait for more]");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "unanswered".into(),
    });
    fixture.ask(Request::CancelSession {
        session: session.clone(),
    });
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
    let rows = waiting(&mut fixture, &session);
    assert_eq!((rows[0].1.as_str(), rows[0].2), ("unanswered", false));
    let id = rows[0].0;
    fixture.ask(Request::RemoveQueuedMessage { session, id });
}

/// What `event` picks out of everything pushed so far, once something is.
fn pushed<T>(fixture: &Fixture, mut pick: impl FnMut(DaemonEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(found) = fixture.recorder.all().into_iter().find_map(&mut pick) {
            return found;
        }
        assert!(Instant::now() < deadline, "it was never pushed");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn an_agent_spoken_to_over_a_protocol_writes_a_commit_message() {
    for (agent, file, answer) in [
        ("codex", "parser.rs", "[codex:Write a git commit message"),
        ("gemini", "parser.rs", "[acp:"),
        ("ginka", "parser.rs", "[acp:"),
        // It asks to do something first, and there is nobody to ask.
        ("codex", "permission.rs", "[decision:decline]"),
    ] {
        let mut fixture = Fixture::new();
        fixture.use_codex_app_server();
        let worktree = match fixture.ask(Request::ListWorkspaces { project: None }) {
            Response::Workspaces { workspaces } => workspaces
                .into_iter()
                .find(|summary| summary.id() == fixture.workspace)
                .map(|summary| summary.worktree.path)
                .unwrap(),
            other => panic!("expected workspaces, got {other:?}"),
        };
        std::fs::write(worktree.join(file), "fn parse() {}\n").unwrap();
        fixture.ask(Request::GenerateCommitMessage {
            workspace: fixture.workspace.clone(),
            generation_id: None,
            agent: Some(agent.into()),
            staged: false,
            paths: Vec::new(),
        });
        let (message, error) = pushed(&fixture, |event| match event {
            DaemonEvent::CommitMessageGenerated { message, error, .. } => Some((message, error)),
            _ => None,
        });
        assert_eq!(error, None, "{agent}");
        let message = message.unwrap();
        assert!(message.starts_with(answer), "{agent}: {message}");
    }
}

#[test]
fn the_next_prompt_is_suggested_once_for_where_a_conversation_stands() {
    let said = |text: &str| {
        [
            r#"{"type":"system","subtype":"init","session_id":"one"}"#.to_string(),
            serde_json::json!({"type": "assistant",
                "message": {"content": [{"type": "text", "text": text}]}})
            .to_string(),
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one"}"#
                .to_string(),
        ]
        .join("\n")
    };
    let suggestions = |fixture: &Fixture| -> Vec<(Option<String>, Option<String>)> {
        fixture
            .recorder
            .all()
            .into_iter()
            .filter_map(|event| match event {
                DaemonEvent::PromptSuggested { text, error, .. } => Some((text, error)),
                _ => None,
            })
            .collect()
    };
    let wait_for = |fixture: &Fixture, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while suggestions(fixture).len() < count {
            assert!(Instant::now() < deadline, "no suggestion was pushed");
            std::thread::sleep(Duration::from_millis(25));
        }
        suggestions(fixture).pop().unwrap()
    };
    let mut fixture = Fixture::new();
    let session = fixture.start(&said("Fixed; it has no test yet."), "Fix the parser");
    fixture.settle(&session);
    let ask = || Request::SuggestPrompt {
        session: session.clone(),
    };

    std::fs::write(&fixture.script, said("Add a test for it")).unwrap();
    fixture.ask(ask());
    let first = (Some("Add a test for it".to_string()), None);
    assert_eq!(wait_for(&fixture, 1), first);

    // Nothing was said since: the same again, and no model is asked.
    std::fs::write(&fixture.script, said("Something else")).unwrap();
    fixture.ask(ask());
    assert_eq!(wait_for(&fixture, 2), first);

    // The conversation goes on, and neither question became part of it.
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "And the docs".into(),
    });
    // What the script says now is the turn's answer: it has ended.
    fixture.wait_for_said(&session, "Something else");
    fixture.ask(ask());
    assert_eq!(
        wait_for(&fixture, 3),
        (Some("Something else".to_string()), None)
    );
    match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => assert_eq!(sessions.len(), 1),
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn codex_reads_a_message_in_the_turn_that_is_running() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[codex:wait for more]");
    for text in ["unanswered", "go on"] {
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: text.into(),
        });
    }
    // Codex took both and gave its model the second; the first is next.
    let transcript = fixture.wait_for_said(&session, "[codex:unanswered]");
    assert_eq!(
        exchange(&transcript),
        [
            "you: wait for more",
            "[codex:wait for more]",
            "you: go on",
            "[steered:go on]",
            "you: unanswered",
            "[codex:unanswered]",
        ]
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    assert!(waiting(&mut fixture, &session).is_empty());
}

#[test]
fn a_message_codex_took_but_did_not_read_survives_a_stop() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[codex:wait for more]");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "unanswered".into(),
    });
    assert!(waiting(&mut fixture, &session)[0].2, "it is with Codex");
    fixture.ask(Request::CancelSession {
        session: session.clone(),
    });
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
    let rows = waiting(&mut fixture, &session);
    assert_eq!((rows[0].1.as_str(), rows[0].2), ("unanswered", false));
    let id = rows[0].0;
    fixture.ask(Request::RemoveQueuedMessage { session, id });
}

#[test]
fn a_message_codex_refuses_is_the_next_turn() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "wait for more");
    wait_while_running(&mut fixture, &session, "[codex:wait for more]");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "too late".into(),
    });
    let transcript = fixture.wait_for_said(&session, "[codex:too late]");
    assert_eq!(
        exchange(&transcript)[2..],
        ["you: too late", "[codex:too late]"],
        "said once"
    );
}

#[test]
fn a_message_sent_before_codex_opened_the_turn_still_goes_into_it() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "slowly wait for more");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "go on".into(),
    });
    let transcript = fixture.wait_for_said(&session, "[steered:go on]");
    assert_eq!(
        exchange(&transcript)[1..],
        [
            "[codex:slowly wait for more]",
            "you: go on",
            "[steered:go on]"
        ]
    );
}

#[test]
fn a_favorite_is_marked_on_the_model_until_it_is_taken_back() {
    let mut fixture = Fixture::new();
    let set = |model: &str, favorite| Request::SetFavoriteModel {
        agent: "claude".into(),
        model: model.into(),
        favorite,
    };
    let marked = |fixture: &mut Fixture| match fixture.service.handle(Request::ListAgents) {
        Ok(Response::Agents { agents }) => agents
            .into_iter()
            .flat_map(|agent| agent.models)
            .filter(|model| model.favorite)
            .map(|model| model.id)
            .collect::<Vec<_>>(),
        other => panic!("expected agents, got {other:?}"),
    };
    let model = match fixture.service.handle(Request::ListAgents).unwrap() {
        Response::Agents { agents } => {
            let claude = agents.into_iter().find(|agent| agent.id == "claude");
            claude.unwrap().models[1].id.clone()
        }
        other => panic!("expected agents, got {other:?}"),
    };
    assert!(fixture.service.handle(set("no-such-model", true)).is_err());
    fixture.service.handle(set(&model, true)).unwrap();
    assert_eq!(marked(&mut fixture), std::slice::from_ref(&model));
    fixture.service.handle(set(&model, false)).unwrap();
    assert!(marked(&mut fixture).is_empty());
    assert!(fixture.service.handle(set(&model, false)).is_err());
}

#[test]
fn an_acp_agent_runs_on_the_model_chosen_and_its_models_are_learned() {
    let mut fixture = Fixture::new();
    let listed = |fixture: &mut Fixture| match fixture.ask(Request::ListAgents) {
        Response::Agents { agents } => agents
            .into_iter()
            .find(|agent| agent.id == "gemini")
            .unwrap()
            .models
            .into_iter()
            .map(|model| {
                let efforts = model.reasoning_efforts.len();
                (model.id, model.is_default, efforts)
            })
            .collect::<Vec<_>>(),
        other => panic!("expected the agents, got {other:?}"),
    };
    let model = |id: &str, default, efforts| (id.to_string(), default, efforts);
    assert_eq!(listed(&mut fixture), vec![], "nothing asks a test's agent");

    let session = fixture.start_with("gemini", "", "which model?");
    fixture.wait_for_said(&session, "[on:fast:low]");
    fixture.settle(&session);
    assert_eq!(
        listed(&mut fixture),
        vec![model("fast", true, 0), model("careful", false, 0)]
    );
    assert!(fixture.recorder.all().contains(&DaemonEvent::AgentsChanged));

    let choose = |model: Option<&str>, effort: Option<&str>| Request::UpdateSessionOptions {
        session: session.clone(),
        model: model.map(str::to_string),
        reasoning_effort: effort.map(str::to_string),
        service_tier: None,
    };
    let Response::SessionOptionsApplied { outcome, .. } =
        fixture.ask(choose(Some("careful"), Some("high")))
    else {
        panic!("the options were not applied");
    };
    assert!(outcome.absorbed(), "the conversation goes on");
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "and now which model?".into(),
    });
    fixture.wait_for_said(&session, "[on:careful:high]");
    fixture.settle(&session);
    // The default is still the agent's own choice, and the levels are in.
    let known = vec![model("fast", true, 0), model("careful", false, 2)];
    assert_eq!(listed(&mut fixture), known);

    // A model it does not have fails the turn rather than running another.
    fixture.ask(choose(Some("gone"), None));
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "a third time, which model?".into(),
    });
    fixture.wait_for_state(&session, SessionState::Failed);
    assert_eq!(
        fixture.stored(&session).summary.as_deref(),
        Some("Gemini does not offer the model gone")
    );

    // Added by hand, it is offered beside the agent's own and tried.
    let set = |id: &str, added| Request::SetAddedModel {
        agent: "gemini".into(),
        model: id.into(),
        added,
    };
    fixture.ask(set(" gone ", true));
    let mut with_added = known.clone();
    with_added.push(model("gone", false, 0));
    assert_eq!(listed(&mut fixture), with_added);
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "once more, which model?".into(),
    });
    fixture.wait_for_said(&session, "[on:gone:");
    fixture.settle(&session);
    for refused in ["fast", "two words", "-p", ""] {
        assert!(fixture.service.handle(set(refused, true)).is_err());
    }
    let refused = fixture
        .service
        .handle(Request::SetAddedModel {
            agent: "opencode".into(),
            model: "gone".into(),
            added: true,
        })
        .unwrap_err();
    assert!(
        refused.message.contains("only the models it lists"),
        "{}",
        refused.message
    );
    fixture.restart();
    assert_eq!(listed(&mut fixture), with_added, "it outlives the daemon");
    fixture.ask(set("gone", false));
    assert_eq!(listed(&mut fixture), known);
    assert!(fixture.service.handle(set("gone", false)).is_err());

    // Back to the agent's own choice, which the old conversation is past.
    let Response::SessionOptionsApplied { outcome, .. } = fixture.ask(choose(None, None)) else {
        panic!("the options were not applied");
    };
    assert!(!outcome.absorbed());

    fixture.restart();
    assert_eq!(listed(&mut fixture), known, "the list outlives the daemon");
}

#[test]
fn an_agent_whose_models_are_unknown_is_asked_once_in_the_background() {
    let mut fixture = Fixture::new();
    fixture.restart_with(|service| service.with_model_discovery());
    let gemini = |fixture: &mut Fixture| match fixture.ask(Request::ListAgents) {
        Response::Agents { agents } => {
            agents
                .into_iter()
                .find(|agent| agent.id == "gemini")
                .unwrap()
                .models
        }
        other => panic!("expected the agents, got {other:?}"),
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while gemini(&mut fixture).is_empty() {
        assert!(Instant::now() < deadline, "the models were never learned");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(gemini(&mut fixture).len(), 2);
    assert!(
        fixture.recorder.all().contains(&DaemonEvent::AgentsChanged),
        "the windows hear of it"
    );
}

#[test]
fn an_acp_permission_request_waits_for_the_reader_and_carries_the_choice_back() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with("gemini", "", "needs permission");
    fixture.wait_for_state(&session, SessionState::AwaitingInput);
    let asked = fixture
        .transcript(&session)
        .into_iter()
        .find_map(|entry| match entry {
            TranscriptPayload::Agent {
                event: AgentEvent::AskUser { id, options, .. },
            } => Some((id, options)),
            _ => None,
        })
        .expect("the question is recorded");
    assert_eq!(asked.1, vec!["Allow", "Reject"]);
    fixture.ask(Request::RespondToAgent {
        session: session.clone(),
        request_id: asked.0,
        response: "Allow".into(),
    });
    fixture.wait_for_said(&session, "[permission:yes]");
}

#[test]
fn claude_asks_before_a_command_and_the_readers_choice_goes_back_on_its_input() {
    let mut fixture = Fixture::new();
    let script = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-ask"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[args:{args}]"}]}}"#,
        r#"{"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"cargo test"}}}"#,
        "#read",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":{stdin_json}}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-ask"}"#,
    ]
    .join("\n");
    let session = fixture.start_with("claude", &script, "run the tests");
    fixture.wait_for_state(&session, SessionState::AwaitingInput);
    let transcript = fixture.transcript(&session);
    assert!(
        spoken(&transcript).contains("--permission-prompt-tool stdio"),
        "asked over the pipes rather than refused: {}",
        spoken(&transcript)
    );
    let (id, question, options) = transcript
        .into_iter()
        .find_map(|entry| match entry {
            TranscriptPayload::Agent {
                event:
                    AgentEvent::AskUser {
                        id,
                        question,
                        options,
                        ..
                    },
            } => Some((id, question, options)),
            _ => None,
        })
        .expect("the ask is recorded as a card");
    assert!(question.contains("cargo test"), "{question}");
    assert_eq!(
        options,
        vec!["Allow", "Always allow in this project", "Deny"]
    );

    fixture.ask(Request::RespondToAgent {
        session: session.clone(),
        request_id: id,
        response: "Allow".into(),
    });
    let transcript = fixture.wait_for_said(&session, r#""behavior":"allow""#);
    let said = spoken(&transcript);
    assert!(said.contains(r#""request_id":"req-1""#), "{said}");
    assert!(said.contains(r#""command":"cargo test""#), "{said}");
}

/// The id and choices of the last card an agent raised, if it raised one.
fn last_card(transcript: &[TranscriptPayload]) -> Option<(String, Vec<String>)> {
    transcript.iter().rev().find_map(|entry| match entry {
        TranscriptPayload::Agent {
            event: AgentEvent::AskUser { id, options, .. },
        } => Some((id.clone(), options.clone())),
        _ => None,
    })
}

#[test]
fn a_command_allowed_for_good_is_not_asked_about_again_until_it_is_taken_back() {
    let mut fixture = Fixture::new();
    let script = |command: &str| {
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-ask"}"#.to_string(),
            format!(
                r#"{{"type":"control_request","request_id":"req-1","request":{{"subtype":"can_use_tool","tool_name":"Bash","input":{{"command":"{command}"}}}}}}"#
            ),
            "#read".to_string(),
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{stdin_json}}]}}"#
                .to_string(),
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-ask"}"#
                .to_string(),
        ]
        .join("\n")
    };
    let allow = r#""behavior":"allow""#;
    let first = fixture.start_with("claude", &script("cargo test"), "run the tests");
    fixture.wait_for_state(&first, SessionState::AwaitingInput);
    let (id, _) = last_card(&fixture.transcript(&first)).unwrap();
    fixture.ask(Request::RespondToAgent {
        session: first.clone(),
        request_id: id,
        response: "Always allow in this project".into(),
    });
    fixture.wait_for_said(&first, allow);

    // Another conversation in the project goes ahead, and says why.
    let second = fixture.start_with("claude", &script("cargo test"), "and again");
    let transcript = fixture.wait_for_said(&second, allow);
    assert_eq!(last_card(&transcript), None);
    assert!(transcript.iter().any(|entry| matches!(
        entry,
        TranscriptPayload::Agent { event: AgentEvent::PreApproved { request } }
            if request.contains("cargo test")
    )));

    // A command that only starts the same way is asked about.
    let longer = fixture.start_with("claude", &script("cargo test && ls"), "more");
    fixture.wait_for_state(&longer, SessionState::AwaitingInput);
    fixture.ask(Request::CancelSession { session: longer });

    // A turn that may only read does not use it, nor offer it.
    std::fs::write(&fixture.script, script("cargo test")).unwrap();
    fixture.ask(Request::SendMessage {
        session: second.clone(),
        text: "/plan the next step".into(),
    });
    fixture.wait_for_state(&second, SessionState::AwaitingInput);
    let (id, options) = last_card(&fixture.transcript(&second)).unwrap();
    assert_eq!(options, vec!["Allow", "Deny"]);
    let refused = fixture.service.handle(Request::RespondToAgent {
        session: second.clone(),
        request_id: id,
        response: "Always allow in this project".into(),
    });
    assert!(refused.is_err(), "{refused:?}");
    fixture.ask(Request::CancelSession { session: second });

    // Taken back, it is asked about again.
    let approvals = match fixture.ask(Request::ListApprovals { project: None }) {
        Response::Approvals { approvals } => approvals,
        other => panic!("expected approvals, got {other:?}"),
    };
    assert_eq!(approvals.len(), 1);
    assert_eq!(approvals[0].subject, "cargo test");
    fixture.ask(Request::ForgetApproval {
        id: approvals[0].id,
    });
    let last = fixture.start_with("claude", &script("cargo test"), "once more");
    fixture.wait_for_state(&last, SessionState::AwaitingInput);
    fixture.ask(Request::CancelSession { session: last });
}

#[test]
fn codex_asks_before_a_command_over_its_app_server_and_carries_on_in_the_thread() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "needs permission");
    fixture.wait_for_state(&session, SessionState::AwaitingInput);
    let (id, question, options) = fixture
        .transcript(&session)
        .into_iter()
        .find_map(|entry| match entry {
            TranscriptPayload::Agent {
                event:
                    AgentEvent::AskUser {
                        id,
                        question,
                        options,
                        ..
                    },
            } => Some((id, question, options)),
            _ => None,
        })
        .expect("the approval is recorded as a card");
    assert!(question.contains("cargo test"), "{question}");
    assert_eq!(
        options,
        vec![
            "Allow",
            "Allow for this session",
            "Always allow in this project",
            "Deny"
        ]
    );

    fixture.ask(Request::RespondToAgent {
        session: session.clone(),
        request_id: id,
        response: "Allow for this session".into(),
    });
    fixture.wait_for_said(&session, "[decision:acceptForSession]");
    assert_eq!(
        fixture.stored(&session).vendor_session_id.as_deref(),
        Some("th-fake")
    );

    // The next turn continues the same thread.
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "again".into(),
    });
    fixture.wait_for_said(&session, "[codex:again]");

    // Codex forgot with its process; the session did not. The same command
    // goes ahead without another card.
    let cards = |fixture: &mut Fixture| {
        fixture
            .transcript(&session)
            .iter()
            .filter(|entry| {
                matches!(
                    entry,
                    TranscriptPayload::Agent {
                        event: AgentEvent::AskUser { .. }
                    }
                )
            })
            .count()
    };
    assert_eq!(cards(&mut fixture), 1);
    fixture.wait_for_state(&session, SessionState::Finished);
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "needs permission".into(),
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while spoken(&fixture.transcript(&session))
        .matches("[decision:acceptForSession]")
        .count()
        < 2
    {
        assert!(std::time::Instant::now() < deadline, "never went ahead");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(cards(&mut fixture), 1);

    // Nor does it carry to another session.
    let other = fixture.start_with("codex", "", "needs permission");
    fixture.wait_for_state(&other, SessionState::AwaitingInput);
    fixture.ask(Request::CancelSession { session: other });
}

#[test]
fn a_chat_job_starts_a_conversation_and_is_skipped_while_it_is_working() {
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-cron"}"#,
            "#sleep 1500",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[cron:{prompt}]"}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-cron"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let job = match fixture.ask(Request::SaveCronJob {
        id: None,
        project: ginka_protocol::ProjectName("comet".into()),
        workspace: Some(fixture.workspace.clone()),
        session: None,
        name: "morning review".into(),
        schedule: "0 9 * * 1-5".into(),
        via: ginka_protocol::model::CronVia::Chat,
        agent: Some("claude".into()),
        body: "review yesterday's changes".into(),
        precheck: None,
        enabled: true,
    }) {
        Response::CronJob { job } => job,
        other => panic!("expected a job, got {other:?}"),
    };

    let started = match fixture.ask(Request::RunCronJob { id: job.id }) {
        Response::CronJob { job } => job.last_run.expect("it ran"),
        other => panic!("expected a job, got {other:?}"),
    };
    assert_eq!(started.outcome, ginka_protocol::model::CronOutcome::Started);
    let session = SessionId(started.detail.expect("the conversation it started"));

    // Still working: the next firing does not start a second one.
    match fixture.ask(Request::RunCronJob { id: job.id }) {
        Response::CronJob { job } => assert_eq!(
            job.last_run.map(|run| run.outcome),
            Some(ginka_protocol::model::CronOutcome::Skipped)
        ),
        other => panic!("expected a job, got {other:?}"),
    }

    let transcript = fixture.wait_for_said(&session, "[cron:review yesterday's changes]");
    assert!(transcript.iter().any(|entry| matches!(
        entry,
        TranscriptPayload::User { text } if text == "review yesterday's changes"
    )));
}

#[test]
fn a_long_transcript_is_read_from_its_end_a_page_at_a_time() {
    let mut fixture = Fixture::new();
    let session = fixture.start(&default_script_for_pages(), "first");
    fixture.settle(&session);
    let all = fixture.transcript_entries(&session);
    assert!(all.len() >= 4, "{all:?}");
    let last = all.last().unwrap().seq;

    let page = |fixture: &mut Fixture, before: Option<u64>, limit: u32| -> Vec<u64> {
        match fixture.ask(Request::SessionTranscriptTail {
            session: session.clone(),
            before,
            limit,
        }) {
            Response::Transcript { entries } => entries.iter().map(|entry| entry.seq).collect(),
            other => panic!("expected a transcript, got {other:?}"),
        }
    };
    assert_eq!(
        page(&mut fixture, None, 2),
        [last - 1, last],
        "the end, oldest first"
    );
    assert_eq!(
        page(&mut fixture, Some(last - 1), 2),
        [last - 3, last - 2],
        "the page before"
    );
    assert_eq!(
        page(&mut fixture, Some(2), 10),
        [1],
        "the start, however much was asked"
    );
    assert!(page(&mut fixture, Some(1), 10).is_empty());
}

fn default_script_for_pages() -> String {
    [
        r#"{"type":"system","subtype":"init","session_id":"vendor-pages"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"one"}]}}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"two"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"vendor-pages"}"#,
    ]
    .join("\n")
}

#[test]
fn a_ticket_an_agent_raised_starts_in_its_own_session_once() {
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-1","usage":{"input_tokens":1,"output_tokens":1}}"#,
    ]
    .join("\n");
    let raiser = fixture.start(&answer, "fix the parser");
    fixture.settle(&raiser);

    let ticket = match fixture.ask(Request::RaiseTicket {
        workspace: None,
        from_session: Some(raiser.clone()),
        title: "Remove the dead retry helper".into(),
        summary: "Spotted while fixing the parser.".into(),
        prompt: "Delete retry() in src/net.rs and its tests.".into(),
    }) {
        Response::Ticket { ticket } => ticket,
        other => panic!("expected a ticket, got {other:?}"),
    };
    assert_eq!(
        ticket.workspace, fixture.workspace,
        "the raiser's workspace"
    );
    assert!(fixture.recorder.all().iter().any(|event| matches!(
        event,
        DaemonEvent::TicketsChanged { workspace } if workspace == &fixture.workspace
    )));
    match fixture.ask(Request::ListTickets {
        workspace: Some(fixture.workspace.clone()),
        all: false,
    }) {
        Response::Tickets { tickets } => assert_eq!(tickets, vec![ticket.clone()]),
        other => panic!("expected tickets, got {other:?}"),
    }

    let started = match fixture.ask(Request::StartTicket {
        ticket: ticket.id.clone(),
        agent: None,
        branch: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_ne!(started.id, raiser);
    assert_eq!(started.agent, "claude", "the raiser's agent picks it up");
    fixture.settle(&started.id);
    assert_eq!(
        fixture.transcript(&started.id).first(),
        Some(&TranscriptPayload::User {
            text: "Delete retry() in src/net.rs and its tests.".into()
        })
    );
    match fixture.ask(Request::ListTickets {
        workspace: None,
        all: true,
    }) {
        Response::Tickets { tickets } => {
            assert_eq!(tickets[0].session.as_ref(), Some(&started.id));
        }
        other => panic!("expected tickets, got {other:?}"),
    }
    let again = fixture
        .service
        .handle(Request::StartTicket {
            ticket: ticket.id.clone(),
            agent: None,
            branch: None,
        })
        .unwrap_err();
    assert!(
        again.message.contains("already started"),
        "{}",
        again.message
    );
}

#[test]
fn a_message_between_sessions_says_who_sent_it_and_how_to_answer() {
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-1"}"#,
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-1","usage":{"input_tokens":1,"output_tokens":1}}"#,
    ]
    .join("\n");
    let sender = fixture.start(&answer, "review the plan");
    fixture.settle(&sender);
    let receiver = fixture.start(&answer, "write the code");
    fixture.settle(&receiver);

    fixture.ask(Request::MessageSession {
        from: sender.clone(),
        to: receiver.clone(),
        text: "Step 2 is missing a test.".into(),
    });
    fixture.settle(&receiver);
    let transcript = fixture.transcript(&receiver);
    let said = transcript
        .iter()
        .find_map(|entry| match entry {
            TranscriptPayload::User { text } if text.contains("Step 2") => Some(text.clone()),
            _ => None,
        })
        .expect("the message reached the receiver");
    assert!(
        said.contains(&format!("Message from Ginka session {sender}")),
        "{said}"
    );
    assert!(said.contains("ginka_session_send"), "{said}");

    let to_self = fixture
        .service
        .handle(Request::MessageSession {
            from: sender.clone(),
            to: sender.clone(),
            text: "hi".into(),
        })
        .unwrap_err();
    assert!(to_self.message.contains("itself"));
}

#[test]
fn a_turn_a_usage_limit_refused_resumes_itself_once_the_window_resets() {
    let mut fixture = Fixture::new();
    let resets_at = 1_900_000_000_i64;
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-limit"}"#.to_string(),
            format!(
                r#"{{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|{resets_at}","session_id":"vendor-limit"}}"#
            ),
        ]
        .join("\n"),
        "refactor the parser",
    );
    assert_eq!(fixture.settle(&session), SessionState::Failed);

    // The hold is placed as the turn's task winds down, just after the state.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let (messages, paused, resume_at) = loop {
        match fixture.ask(Request::QueuedMessages {
            session: session.clone(),
        }) {
            Response::QueuedMessages {
                messages,
                paused,
                resume_at: Some(at),
                ..
            } => break (messages, paused, at),
            _ => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the queue was never held"
                );
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    };
    assert!(paused);
    assert_eq!(resume_at, resets_at + ginka_core::agent::RESUME_MARGIN_SECS);
    assert_eq!(
        messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>(),
        [ginka_core::agent::CONTINUE_AFTER_LIMIT],
        "an empty queue gets something to resume with"
    );

    // Not before the reset…
    assert_eq!(fixture.service.resume_limited_queues(resets_at), 0);
    // …and once it is past, the continue prompt goes out as a new turn.
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"vendor-limit"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"picked up","session_id":"vendor-limit"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    assert_eq!(fixture.service.resume_limited_queues(resume_at), 1);
    // The resumed turn starts on its own task, so the old Failed can still
    // be showing: wait for the new turn to end rather than for any end.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while fixture.settle(&session) != SessionState::Finished {
        assert!(
            std::time::Instant::now() < deadline,
            "the resumed turn never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let transcript = fixture.transcript(&session);
    assert!(transcript.iter().any(|entry| matches!(
        entry,
        TranscriptPayload::User { text } if text == ginka_core::agent::CONTINUE_AFTER_LIMIT
    )));
    match fixture.ask(Request::QueuedMessages { session }) {
        Response::QueuedMessages {
            messages,
            paused,
            resume_at,
            ..
        } => {
            assert!(messages.is_empty() && !paused && resume_at.is_none());
        }
        other => panic!("expected the queue, got {other:?}"),
    }
}

#[test]
fn holding_a_limited_queue_by_hand_cancels_its_resume() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"vendor-hold"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"Claude AI usage limit reached|1900000000","session_id":"vendor-hold"}"#,
        ]
        .join("\n"),
        "go",
    );
    fixture.settle(&session);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !matches!(
        fixture.ask(Request::QueuedMessages {
            session: session.clone()
        }),
        Response::QueuedMessages {
            resume_at: Some(_),
            ..
        }
    ) {
        assert!(
            std::time::Instant::now() < deadline,
            "the queue was never held"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    fixture.ask(Request::SetQueuePaused {
        session: session.clone(),
        paused: true,
    });
    assert_eq!(fixture.service.resume_limited_queues(i64::MAX), 0);
    match fixture.ask(Request::QueuedMessages { session }) {
        Response::QueuedMessages {
            paused, resume_at, ..
        } => assert!(paused && resume_at.is_none()),
        other => panic!("expected the queue, got {other:?}"),
    }
}

#[test]
fn conflicts_go_to_the_conversation_that_made_the_branch() {
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-merge"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-merge"}"#,
    ]
    .join("\n");
    let session = fixture.start(&answer, "change shared.txt");
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    // Nothing conflicted yet: the request is refused rather than sent.
    let refused = fixture
        .service
        .handle(Request::ResolveConflicts {
            workspace: fixture.workspace.clone(),
            agent: None,
        })
        .unwrap_err();
    assert!(
        refused.message.contains("nothing is conflicted"),
        "{refused:?}"
    );

    let path = fixture.workspace_path();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&path)
            .args([
                "-c",
                "user.email=t@ginka.invalid",
                "-c",
                "user.name=T",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .unwrap()
            .success()
    };
    let base = support::git(&path, &["rev-parse", "HEAD"]);
    std::fs::write(path.join("shared.txt"), "ours\n").unwrap();
    assert!(git(&["add", "-A"]) && git(&["commit", "-qm", "ours"]));
    assert!(git(&["checkout", "-q", "-b", "theirs", &base]));
    std::fs::write(path.join("shared.txt"), "theirs\n").unwrap();
    assert!(git(&["add", "-A"]) && git(&["commit", "-qm", "theirs"]));
    assert!(git(&["checkout", "-q", "-"]));
    assert!(
        !git(&["merge", "-q", "theirs"]),
        "the merge stops on the conflict"
    );

    match fixture
        .service
        .handle(Request::ResolveConflicts {
            workspace: fixture.workspace.clone(),
            agent: None,
        })
        .unwrap()
    {
        Response::Session { session: answered } => assert_eq!(answered.id, session),
        other => panic!("expected the session, got {other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let asked = fixture.transcript(&session).iter().any(|entry| {
            matches!(
                entry,
                TranscriptPayload::User { text }
                    if text.starts_with("A merge in this worktree stopped on conflicts in 1 file")
                        && text.contains("- shared.txt")
            )
        });
        if asked {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the agent was never asked"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn a_commit_a_hook_refused_goes_back_to_the_agent_with_the_hook_output() {
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-hook"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-hook"}"#,
    ]
    .join("\n");
    let session = fixture.start(&answer, "write the parser");
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let path = fixture.workspace_path();
    let hooks = std::path::PathBuf::from(support::git(
        &path,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
    ));
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho 'lint: trailing whitespace in parser.rs' >&2\nexit 1\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(path.join("parser.rs"), "fn parse() {} \n").unwrap();

    let refused = fixture
        .service
        .handle(Request::Commit {
            workspace: fixture.workspace.clone(),
            message: "Add the parser".into(),
            all: true,
            amend: false,
            paths: Vec::new(),
        })
        .unwrap_err();
    assert!(
        refused.message.contains("trailing whitespace in parser.rs"),
        "the refusal carries what the hook said: {refused:?}"
    );

    match fixture
        .service
        .handle(Request::FixCommitFailure {
            workspace: fixture.workspace.clone(),
            message: "Add the parser".into(),
            output: refused.message.clone(),
            agent: None,
        })
        .unwrap()
    {
        Response::Session { session: answered } => assert_eq!(answered.id, session),
        other => panic!("expected the session, got {other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let asked = fixture.transcript(&session).iter().any(|entry| {
            matches!(entry, TranscriptPayload::User { text }
                if text.starts_with("A commit in this worktree was refused")
                    && text.contains("- parser.rs")
                    && text.contains("Add the parser")
                    && text.contains("trailing whitespace in parser.rs"))
        });
        if asked {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the agent was never asked"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[test]
fn a_branch_with_nothing_on_it_gets_no_written_pull_request() {
    // The details are written off the request path, like a commit message;
    // a branch with no commits since its base has nothing to describe, and
    // says so through the same event a success would use.
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.ask(Request::CreateGeneratedPullRequest {
            workspace: fixture.workspace.clone(),
            draft: true,
            agent: Some("claude".into()),
        }),
        Response::Ack
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some((url, error)) = fixture
            .recorder
            .all()
            .into_iter()
            .find_map(|event| match event {
                DaemonEvent::PullRequestOpened { url, error, .. } => Some((url, error)),
                _ => None,
            })
        {
            assert_eq!(url, None);
            let error = error.unwrap_or_default();
            assert!(
                error.contains("no commits") || error.contains("no branch named"),
                "{error}"
            );
            return;
        }
        assert!(Instant::now() < deadline, "no answer arrived");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn plan_runs_one_turn_read_only_and_the_next_goes_back_to_the_conversations_mode() {
    // MonoCode's /plan: a turn to think in, without changing the mode the
    // conversation was started with (N2 only forbids widening it).
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-plan"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "start".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: Some(ginka_protocol::AccessMode::Auto),
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    let told = spoken(&fixture.wait_for_said(&session.id, "start"));
    assert!(told.contains("--sandbox workspace-write"), "{told}");

    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "/plan sketch the migration".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "sketch the migration"));
    let planned = &told[told.rfind("resume t-plan").expect("resumed")..];
    assert!(planned.contains("sandbox_mode=\"read-only\""), "{planned}");
    assert!(!planned.contains("workspace-write"), "{planned}");
    assert!(
        planned.contains("Do not change any files"),
        "the turn is told why it cannot write: {planned}"
    );
    assert!(
        !fixture.transcript(&session.id).iter().any(
            |entry| matches!(entry, TranscriptPayload::User { text } if text.starts_with("/plan"))
        ),
        "the command word is Ginka's, not part of the conversation"
    );

    fixture.ask(Request::SendMessage {
        session: session.id.clone(),
        text: "now build it".into(),
    });
    let told = spoken(&fixture.wait_for_said(&session.id, "now build it"));
    let built = &told[told.rfind("resume t-plan").expect("resumed")..];
    assert!(
        built.contains("sandbox_mode=\"workspace-write\""),
        "{built}"
    );
    assert_eq!(
        fixture.stored(&session.id).access_mode,
        ginka_protocol::AccessMode::Auto
    );
}

/// What a Codex turn says back: every argument it was started with.
const CODEX_ECHO: &str = r#"{"type":"thread.started","thread_id":"t-echo"}
{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}
{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#;

#[test]
fn slash_review_reads_only_and_a_command_file_of_that_name_replaces_it() {
    let mut fixture = Fixture::new();
    let session = fixture.start_with("codex", CODEX_ECHO, "/review the parser");
    let told = spoken(&fixture.wait_for_said(&session, "/review the parser"));
    assert!(told.contains("read the uncommitted changes"), "{told}");
    assert!(told.contains("read-only"), "{told}");
    assert!(!told.contains("workspace-write"), "{told}");

    let root = fixture.workspace_path();
    let commands = root.join(".claude/commands");
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(commands.join("review.md"), "Look for typos in $ARGUMENTS\n").unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "/review README.md".into(),
    });
    // Codex does not read these files, so it is told what this one says.
    let told = spoken(&fixture.wait_for_said(&session, "Look for typos in README.md"));
    let second = &told[told.rfind("resume t-echo").expect("resumed")..];
    assert!(!second.contains("read the uncommitted changes"), "{second}");
}

#[test]
fn an_agents_own_commands_are_listed_and_reach_it_untouched() {
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v-1","slash_commands":["compact","context","clear"]}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v-1"}"#,
        ]
        .join("\n"),
        "hello",
    );
    fixture.settle(&session);
    let scopes = |fixture: &mut Fixture, session: Option<SessionId>| match fixture.ask(
        Request::SlashCommands {
            workspace: fixture.workspace.clone(),
            session,
            query: None,
        },
    ) {
        Response::Commands { commands } => commands
            .into_iter()
            .map(|command| (command.name, command.scope))
            .collect::<std::collections::HashMap<_, _>>(),
        other => panic!("expected commands, got {other:?}"),
    };
    use ginka_protocol::CommandScope;
    for named in [None, Some(session.clone())] {
        let found = scopes(&mut fixture, named);
        assert_eq!(found["context"], CommandScope::Provider);
        assert_eq!(found["compact"], CommandScope::BuiltIn);
        assert_eq!(found["clear"], CommandScope::BuiltIn);
    }

    // `/compact` is this agent's to run, with what it was asked to keep.
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "/compact keep the plan".into(),
    });
    fixture.settle(&session);
    assert!(fixture.transcript(&session).iter().any(
        |entry| matches!(entry, TranscriptPayload::User { text } if text == "/compact keep the plan")
    ));

    // An agent that can neither be told to compact nor does it itself is not
    // offered it.
    let silent = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"v-2"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v-2"}"#,
        ]
        .join("\n"),
        "hello",
    );
    fixture.settle(&silent);
    let found = scopes(&mut fixture, Some(silent));
    assert!(!found.contains_key("compact"), "{found:?}");
    assert!(found.contains_key("review"), "{found:?}");
}

#[test]
fn a_conversation_opened_with_plan_keeps_the_mode_it_was_asked_for() {
    let mut fixture = Fixture::new();
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"t-first"}"#,
            r#"{"type":"item.completed","item":{"id":"i0","item_type":"agent_message","text":{args_json}}}"#,
            r#"{"id":"1","msg":{"type":"task_complete","last_agent_message":"done"}}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    let session = match fixture.ask(Request::StartSession {
        workspace: fixture.workspace.clone(),
        agent: "codex".into(),
        prompt: "/plan the rewrite".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        account: None,
        access_mode: Some(ginka_protocol::AccessMode::Auto),
        origin: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(session.access_mode, ginka_protocol::AccessMode::Auto);
    let told = spoken(&fixture.wait_for_said(&session.id, "the rewrite"));
    assert!(told.contains("--sandbox read-only"), "{told}");
    assert!(!told.contains("--sandbox workspace-write"), "{told}");
}

#[test]
fn a_reminder_arrives_in_the_conversation_it_was_set_on() {
    // MonoCode's session reminders: a scheduled prompt that continues an
    // existing conversation rather than starting a new one.
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-remind"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-remind"}"#,
    ]
    .join("\n");
    let session = fixture.start(&answer, "deploy the service");
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let project =
        ginka_protocol::ProjectName(fixture.workspace.0.split('/').next().unwrap().to_string());

    // A shell job cannot be pointed at a conversation.
    assert!(
        fixture
            .service
            .handle(Request::SaveCronJob {
                id: None,
                project: project.clone(),
                workspace: None,
                session: Some(session.clone()),
                name: "nonsense".into(),
                schedule: "@hourly".into(),
                via: ginka_protocol::model::CronVia::Terminal,
                agent: None,
                body: "true".into(),
                precheck: None,
                enabled: true,
            })
            .is_err()
    );

    let job = match fixture.ask(Request::SaveCronJob {
        id: None,
        project,
        workspace: None,
        session: Some(session.clone()),
        name: "check back".into(),
        schedule: "* * * * *".into(),
        via: ginka_protocol::model::CronVia::Chat,
        agent: None,
        body: "Check whether the deploy finished.".into(),
        precheck: None,
        enabled: true,
    }) {
        Response::CronJob { job } => job,
        other => panic!("expected a job, got {other:?}"),
    };
    assert_eq!(job.session.as_ref(), Some(&session));

    let sessions_before = match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => sessions.len(),
        other => panic!("expected sessions, got {other:?}"),
    };
    let later = chrono::Local::now() + chrono::Duration::minutes(2);
    assert_eq!(fixture.service.run_due_cron(later), 1);

    let deadline = Instant::now() + Duration::from_secs(20);
    while !fixture.transcript(&session).iter().any(|entry| {
        matches!(entry, TranscriptPayload::User { text } if text == "Check whether the deploy finished.")
    }) {
        assert!(Instant::now() < deadline, "the reminder never arrived");
        std::thread::sleep(Duration::from_millis(25));
    }
    match fixture.ask(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Response::Sessions { sessions } => {
            assert_eq!(
                sessions.len(),
                sessions_before,
                "no new conversation was started"
            )
        }
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn mcp_servers_are_changed_by_the_vendors_own_cli_in_the_right_place() {
    // The command line is the vendor's (`claude mcp add …`), run with the
    // binary Ginka is configured to use, in the worktree for a project
    // scope; the vendor's refusal is the error.
    let mut fixture = Fixture::new();
    let log = fixture.path("vendor-cli.log");
    let fake = fixture.path("fake-claude.sh");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nif [ \"$3\" = \"refused\" ] || [ \"$5\" = \"refused\" ]; then echo 'already exists' >&2; exit 1; fi\necho \"$PWD|$*\" >> '{}'\n",
            log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut drivers = Registry::with_defaults();
    drivers.insert(Arc::new(ClaudeDriver::with_program(fake.to_string_lossy())));
    fixture.service = Service::new(
        fixture.paths.clone(),
        db::open(&fixture.db_path).unwrap(),
        fixture.recorder.clone(),
    )
    .with_drivers(drivers);

    let spec = |name: &str, scope| ginka_protocol::model::McpServerSpec {
        name: name.into(),
        provider: "claude".into(),
        scope,
        target: ginka_protocol::model::McpTarget::Command {
            program: "npx".into(),
            args: vec!["-y".into(), "docs-mcp".into()],
        },
    };
    fixture.ask(Request::AddMcpServer {
        workspace: Some(fixture.workspace.clone()),
        spec: spec("docs", ginka_protocol::model::McpScope::Project),
    });
    fixture.ask(Request::RemoveMcpServer {
        workspace: Some(fixture.workspace.clone()),
        provider: "claude".into(),
        name: "docs".into(),
        scope: Some(ginka_protocol::model::McpScope::Project),
    });
    let worktree = fixture.workspace_path();
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let canonical = |path: &std::path::Path| std::fs::canonicalize(path).unwrap();
    let (cwd, args) = lines[0].split_once('|').unwrap();
    assert_eq!(canonical(std::path::Path::new(cwd)), canonical(&worktree));
    assert_eq!(args, "mcp add --scope project docs -- npx -y docs-mcp");
    assert_eq!(
        lines[1].split_once('|').unwrap().1,
        "mcp remove --scope project docs"
    );

    // A project scope with no workspace has nowhere to be written.
    let homeless = fixture
        .service
        .handle(Request::AddMcpServer {
            workspace: None,
            spec: spec("docs", ginka_protocol::model::McpScope::Project),
        })
        .unwrap_err();
    assert!(
        homeless.message.contains("needs the workspace"),
        "{homeless:?}"
    );

    // The vendor's refusal is what the reader sees.
    let refused = fixture
        .service
        .handle(Request::AddMcpServer {
            workspace: Some(fixture.workspace.clone()),
            spec: spec("refused", ginka_protocol::model::McpScope::Project),
        })
        .unwrap_err();
    assert!(refused.message.contains("already exists"), "{refused:?}");
}

#[test]
fn a_worktree_or_project_with_a_running_agent_is_not_removed_from_under_it() {
    // Deleting the directory an agent is working in leaves a process
    // writing into nothing, and forgetting its project leaves a session no
    // row can reach. Both wait until the agent has stopped.
    let mut fixture = Fixture::new();
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}"#,
            "#sleep 60000",
            r#"{"type":"result","subtype":"success","is_error":false}"#,
        ]
        .join("\n"),
        "take your time",
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while spoken(&fixture.transcript(&session)).is_empty() {
        assert!(Instant::now() < deadline, "the agent never started");
        std::thread::sleep(Duration::from_millis(20));
    }

    let removed = fixture.service.handle(Request::RemoveWorkspace {
        workspace: fixture.workspace.clone(),
        force: true,
    });
    let error = removed.expect_err("a worktree with a running agent stays");
    assert!(error.message.contains("running"), "{}", error.message);
    assert!(fixture.workspace_path().is_dir());

    let forgotten = fixture.service.handle(Request::RemoveProject {
        project: ProjectName("comet".into()),
    });
    let error = forgotten.expect_err("a project with a running agent stays");
    assert!(error.message.contains("running"), "{}", error.message);

    fixture
        .service
        .handle(Request::CancelSession {
            session: session.clone(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
    fixture
        .service
        .handle(Request::RemoveWorkspace {
            workspace: fixture.workspace.clone(),
            force: true,
        })
        .expect("once the agent has stopped, the worktree can go");
}

#[test]
fn a_rewind_leaves_the_service_free_and_the_workspace_closed_while_git_works() {
    // A rewind snapshots the whole worktree and then rewrites it, which on a
    // large repository takes a while. Other requests are answered meanwhile;
    // the workspace being rewound is not touched by any of them.
    use std::os::unix::fs::PermissionsExt;
    let mut fixture = Fixture::new();
    let path = fixture.workspace_path();
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"v"}"#,
        "leave it alone",
    );
    fixture.settle(&session);
    std::fs::write(path.join("README.md"), "changed since\n").unwrap();
    let checkpoint = fixture
        .checkpoints()
        .into_iter()
        .find(|point| point.turn == 0)
        .expect("the pre-flight checkpoint");

    // A filesystem monitor that says it started and then waits: git asks it
    // on every look at the worktree.
    let started = fixture.path("monitor.started");
    let release = fixture.path("monitor.release");
    let monitor = fixture.path("fsmonitor");
    std::fs::write(
        &monitor,
        format!(
            "#!/bin/sh\ntouch '{}'\nwhile [ ! -f '{}' ]; do sleep 0.05; done\n",
            started.display(),
            release.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).unwrap();
    support::git(
        &path,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );

    let workspace = fixture.workspace.clone();
    let spare = fixture.path("spare");
    let service = Arc::new(Mutex::new(std::mem::replace(
        &mut fixture.service,
        Service::new(
            Paths::with_root(spare),
            db::open_in_memory().unwrap(),
            Arc::new(Recorder::default()),
        ),
    )));
    let rewinding = {
        let service = service.clone();
        let checkpoint = checkpoint.id.clone();
        std::thread::spawn(move || {
            ginka_core::service::handle_shared(&service, Request::RestoreCheckpoint { checkpoint })
        })
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "git never looked at the worktree"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut served = None;
    while Instant::now() < deadline {
        if let Ok(mut service) = service.try_lock() {
            let other = service.handle(Request::ListProjects).is_ok();
            let same = service.handle(Request::WorkspaceHistory {
                workspace: workspace.clone(),
                limit: None,
            });
            served = Some((other, same));
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::write(&release, "").unwrap();
    let rewound = rewinding.join().unwrap();
    support::git(&path, &["config", "--unset", "core.fsmonitor"]);
    fixture.service = Arc::try_unwrap(service)
        .ok()
        .expect("the rewind is done with the service")
        .into_inner()
        .unwrap();

    let (other, same) = served.expect("the service stayed locked while git rewound");
    assert!(other);
    let error = same.expect_err("a workspace being rewound is not worked on");
    assert!(
        error.message.contains("being restored"),
        "{}",
        error.message
    );
    assert!(matches!(rewound, Ok(Response::Ack)), "{rewound:?}");
    assert_ne!(
        std::fs::read_to_string(path.join("README.md")).unwrap(),
        "changed since\n"
    );
    assert!(
        fixture
            .checkpoints()
            .iter()
            .any(|point| point.label.starts_with("before restoring:")),
        "the state the rewind replaced is still kept"
    );
}

#[test]
fn stopping_the_daemon_stops_every_agent_and_what_it_started() {
    // Agents run in process groups of their own, so nothing else ends them
    // when the daemon exits: left behind, they keep editing worktrees and
    // spending tokens with no one watching.
    let mut fixture = Fixture::new();
    let pidfile = fixture.path("child.pid");
    let session = fixture.start(
        &[
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"building"}]}}"#,
            &format!("#spawn {}", pidfile.display()),
            "#sleep 60000",
        ]
        .join("\n"),
        "build it",
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !pidfile.exists() {
        assert!(
            Instant::now() < deadline,
            "the agent never started its child"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let child: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let stopped = fixture.service.stop_everything();

    assert_eq!(stopped, 1, "one agent was running");
    assert_eq!(fixture.settle(&session), SessionState::Cancelled);
    let deadline = Instant::now() + Duration::from_secs(10);
    while alive(child) {
        assert!(
            Instant::now() < deadline,
            "the agent's child outlived the daemon"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// What the fake Claude says: its arguments and the login it was given, on a
/// thread of the given id.
fn says_what_it_was_given(thread: &str) -> String {
    [
        format!(r#"{{"type":"system","subtype":"init","session_id":"{thread}"}}"#),
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"home={env:CLAUDE_CONFIG_DIR}"}]}}"#.into(),
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":{args_json}}]}}"#.into(),
        format!(r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{thread}"}}"#),
    ]
    .join("\n")
}

fn add_account(
    fixture: &mut Fixture,
    id: &str,
    provider: ginka_protocol::ProviderKind,
    isolated: bool,
) -> std::path::PathBuf {
    match fixture.ask(Request::AddAccount {
        id: ginka_protocol::AccountId(id.into()),
        provider,
        label: id.into(),
        home: None,
        isolated,
    }) {
        Response::Account { account } => {
            assert_eq!(account.shared, !isolated);
            account.home.unwrap()
        }
        other => panic!("expected an account, got {other:?}"),
    }
}

fn switch(
    fixture: &mut Fixture,
    session: &SessionId,
    account: Option<&str>,
    agent: Option<&str>,
) -> ginka_protocol::model::Session {
    match fixture.ask(Request::SwitchSession {
        session: session.clone(),
        account: account.map(|id| ginka_protocol::AccountId(id.into())),
        agent: agent.map(str::to_string),
        model: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected the session, got {other:?}"),
    }
}

/// Where the fixture's workspace is on disk.
fn workspace_path(fixture: &mut Fixture) -> std::path::PathBuf {
    match fixture.ask(Request::ListWorkspaces { project: None }) {
        Response::Workspaces { workspaces } => workspaces
            .into_iter()
            .find(|summary| summary.id() == fixture.workspace)
            .map(|summary| summary.worktree.path)
            .unwrap(),
        other => panic!("expected workspaces, got {other:?}"),
    }
}

#[test]
fn a_conversation_goes_on_in_its_own_thread_on_a_login_that_shares() {
    let mut fixture = Fixture::new();
    let home = add_account(
        &mut fixture,
        "claude-work",
        ginka_protocol::ProviderKind::Claude,
        false,
    );
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "the first half");
    fixture.settle(&session);

    let switched = switch(&mut fixture, &session, Some("claude-work"), None);
    assert_eq!(switched.id, session, "the same conversation, in place");
    assert_eq!(switched.account.0, "claude-work");
    assert_eq!(switched.vendor_session_id.as_deref(), Some("vendor-1"));
    assert!(fixture.recorder.all().iter().any(|event| matches!(
        event,
        DaemonEvent::SessionOptionsChanged { session } if session.account.0 == "claude-work"
    )));

    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "the second half".into(),
    });
    let said = spoken(&fixture.wait_for_said(&session, "--resume vendor-1"));
    assert!(said.contains(&format!("home={}", home.display())), "{said}");

    // A fork onto it keeps the thread too.
    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: None,
        agent: None,
        model: None,
        account: Some(ginka_protocol::AccountId("claude".into())),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(forked.vendor_session_id.as_deref(), Some("vendor-1"));
}

#[test]
fn a_conversation_open_in_the_vendors_cli_takes_no_messages_until_it_closes() {
    let mut fixture = Fixture::new();
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "the first half");
    fixture.settle(&session);

    // `cat` stands for the CLI: it runs until its terminal is closed.
    let cli = fixture._work.path().join("claude");
    std::fs::write(&cli, "#!/bin/sh\nexec cat > /dev/null\n").unwrap();
    std::fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut drivers = Fixture::drivers(&fixture.script);
    drivers.insert(Arc::new(ClaudeDriver::with_program(cli.to_string_lossy())));
    fixture.service = Service::new(
        fixture.paths.clone(),
        db::open(&fixture.db_path).unwrap(),
        fixture.recorder.clone(),
    )
    .with_cli_roots(cli_roots(fixture._home.path()))
    .with_drivers(drivers);

    let open = Request::OpenSessionInCli {
        session: session.clone(),
        rows: 24,
        cols: 80,
    };
    let terminal = match fixture.ask(open.clone()) {
        Response::Terminal { terminal } => terminal,
        other => panic!("expected a terminal, got {other:?}"),
    };
    let message = Request::SendMessage {
        session: session.clone(),
        text: "the second half".into(),
    };
    for request in [message.clone(), open] {
        let refused = fixture.service.handle(request).unwrap_err();
        assert!(refused.to_string().contains("own CLI"), "{refused}");
    }

    fixture.ask(Request::CloseTerminal { terminal });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !fixture.recorder.all().iter().any(|event| {
        matches!(event, DaemonEvent::CliSessionClosed { session: closed } if *closed == session)
    }) {
        assert!(std::time::Instant::now() < deadline, "the CLI never closed");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(fixture.ask(message), Response::Ack);
}

#[test]
fn clearing_a_conversation_keeps_its_record_and_starts_the_agent_afresh() {
    let mut fixture = Fixture::new();
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "the first half");
    fixture.settle(&session);

    assert_eq!(
        fixture.ask(Request::SendMessage {
            session: session.clone(),
            text: "/clear".into(),
        }),
        Response::Ack
    );
    assert_eq!(fixture.stored(&session).vendor_session_id, None);

    std::fs::write(&fixture.script, says_what_it_was_given("vendor-2")).unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "something else".into(),
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fixture.stored(&session).vendor_session_id.as_deref() != Some("vendor-2") {
        assert!(
            std::time::Instant::now() < deadline,
            "the agent never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    fixture.settle(&session);
    let entries = fixture.transcript(&session);
    assert!(!spoken(&entries).contains("--resume"), "{entries:?}");
    assert!(
        format!("{entries:?}").contains("the first half"),
        "the record stays"
    );
}

#[test]
fn a_conversation_moved_to_an_isolated_login_or_another_agent_is_handed_the_record() {
    let mut fixture = Fixture::new();
    add_account(
        &mut fixture,
        "claude-alone",
        ginka_protocol::ProviderKind::Claude,
        true,
    );
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "rename the tokenizer");
    fixture.settle(&session);

    let switched = switch(&mut fixture, &session, Some("claude-alone"), None);
    assert_eq!(switched.vendor_session_id, None);
    std::fs::write(&fixture.script, says_what_it_was_given("vendor-2")).unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "go on".into(),
    });
    fixture.wait_for_said(&session, "claude-alone");
    fixture.settle(&session);
    assert_eq!(
        fixture.stored(&session).vendor_session_id.as_deref(),
        Some("vendor-2")
    );

    // To another agent, on that provider's login, with no model carried over.
    let switched = switch(&mut fixture, &session, None, Some("codex"));
    assert_eq!(switched.agent, "codex");
    assert_eq!(switched.account.0, "codex");
    assert_eq!(switched.model, None);
    assert_eq!(switched.vendor_session_id, None);
    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"thread.started","thread_id":"th-9"}"#,
            r#"{"type":"item.completed","item":{"id":"i","type":"agent_message","text":{args_json}}}"#,
            r#"{"type":"turn.completed"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "and now".into(),
    });
    let said = spoken(&fixture.wait_for_said(&session, "and now"));
    assert!(said.contains("rename the tokenizer"), "{said}");
}

#[test]
fn a_working_session_is_not_switched_and_a_wrong_login_is_refused() {
    let mut fixture = Fixture::new();
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "hello");
    fixture.settle(&session);
    let refused = fixture.service.handle(Request::SwitchSession {
        session: session.clone(),
        account: Some(ginka_protocol::AccountId("codex".into())),
        agent: Some("claude".into()),
        model: None,
    });
    assert!(refused.is_err());
    assert_eq!(fixture.stored(&session).account.0, "claude");
}

#[test]
fn what_was_said_in_the_vendors_own_cli_comes_back_before_the_next_message() {
    let mut fixture = Fixture::new();
    let cwd = workspace_path(&mut fixture);
    let session = fixture.start(&says_what_it_was_given("vendor-1"), "begun in ginka");
    fixture.settle(&session);

    let command = match fixture.ask(Request::ResumeCommand {
        session: session.clone(),
    }) {
        Response::ResumeCommand { command } => command,
        other => panic!("expected a command, got {other:?}"),
    };
    assert_eq!(command.args, vec!["--resume", "vendor-1"]);
    assert_eq!(command.cwd, cwd);
    assert!(command.env.is_empty(), "the default login needs nothing");

    // The CLI goes on with the same thread in a terminal, a little later.
    let at = |seconds: i64| {
        chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp() + seconds, 0)
            .unwrap()
            .to_rfc3339()
    };
    let line = |kind: &str, text: &str, when: String| {
        serde_json::json!({"type": kind, "sessionId": "vendor-1", "cwd": cwd,
            "timestamp": when, "message": {"id": text, "role": kind,
                "content": [{"type": "text", "text": text}]}})
        .to_string()
    };
    let file = cli_roots(fixture._home.path())
        .claude
        .unwrap()
        .join("projects")
        .join(ginka_core::cli_sessions::claude_project_dir(&cwd))
        .join("vendor-1.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        [
            line("user", "begun in ginka", at(-60)),
            line("assistant", "answered in ginka", at(-59)),
            line("user", "said in the terminal", at(5)),
            line("assistant", "answered in the terminal", at(6)),
        ]
        .join("\n"),
    )
    .unwrap();
    std::fs::File::options()
        .append(true)
        .open(&file)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(6))
        .unwrap();

    let before = fixture.transcript(&session).len();
    match fixture.ask(Request::SyncCliSession {
        session: session.clone(),
    }) {
        Response::CliSynced { added } => assert_eq!(added, 3, "prompt, reply, turn end"),
        other => panic!("expected a sync, got {other:?}"),
    }
    let after = fixture.transcript(&session);
    assert_eq!(after.len(), before + 3);
    assert_eq!(
        after[before],
        TranscriptPayload::User {
            text: "said in the terminal".into()
        }
    );
    // Read once: nothing is new the second time.
    match fixture.ask(Request::SyncCliSession { session }) {
        Response::CliSynced { added } => assert_eq!(added, 0),
        other => panic!("expected a sync, got {other:?}"),
    }
}

#[test]
fn a_codex_fork_branches_the_thread_over_the_app_server() {
    let mut fixture = Fixture::new();
    fixture.use_codex_app_server();
    let session = fixture.start_with("codex", "", "the original");
    fixture.wait_for_said(&session, "the original");
    fixture.settle(&session);
    let forked = match fixture.ask(Request::ForkSession {
        session: session.clone(),
        after: None,
        agent: None,
        model: None,
        account: None,
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(forked.vendor_session_id.as_deref(), Some("th-fake"));
    fixture.ask(Request::SendMessage {
        session: forked.id.clone(),
        text: "another way".into(),
    });
    fixture.wait_for_said(&forked.id, "another way");
    fixture.settle(&forked.id);
    assert_eq!(
        fixture.stored(&forked.id).vendor_session_id.as_deref(),
        Some("th-branch")
    );
    assert_eq!(
        fixture.stored(&session).vendor_session_id.as_deref(),
        Some("th-fake")
    );
}

/// A read of a watched pull request with one failed check and, when given, a
/// comment by someone who can push.
fn watched(run: u32, comment: Option<&str>) -> ginka_core::pr_watch::Reading {
    use ginka_core::pr_watch::{Reading, Remark, RemarkKind};
    use ginka_protocol::model::{CheckRun, CheckState};
    Reading {
        head: "abc".into(),
        checks: vec![CheckRun {
            name: "test".into(),
            workflow: Some("CI".into()),
            state: CheckState::Failed,
            link: Some(format!("https://github.com/o/r/actions/runs/{run}")),
        }],
        remarks: comment
            .map(|id| Remark {
                id: id.into(),
                author: "ada".into(),
                trusted: true,
                own: false,
                at: 0,
                kind: RemarkKind::Comment,
                url: format!("https://github.com/o/r/pull/7#{id}"),
            })
            .into_iter()
            .collect(),
        ..Reading::default()
    }
}

/// How the workspace's watch stands, as the listing shows it.
fn watch_shown(fixture: &mut Fixture) -> Option<ginka_protocol::PullRequestWatch> {
    match fixture.ask(Request::ListWorkspaces { project: None }) {
        Response::Workspaces { workspaces } => workspaces
            .into_iter()
            .find(|summary| summary.id() == fixture.workspace)
            .and_then(|summary| summary.pull_request_watch),
        other => panic!("expected workspaces, got {other:?}"),
    }
}

/// The next read of the watched pull request, once its conversation is let go
/// of: that comes a moment after its turn is stored as finished.
fn next_read(fixture: &mut Fixture) -> ginka_core::service::WatchPlan {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(plan) = fixture.service.watch_plan().pop() {
            return plan;
        }
        assert!(Instant::now() < deadline, "it was never due again");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A finished conversation watching pull request 7.
fn watching() -> (Fixture, SessionId) {
    let mut fixture = Fixture::new();
    let answer = [
        r#"{"type":"system","subtype":"init","session_id":"vendor-watch"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"vendor-watch"}"#,
    ]
    .join("\n");
    let session = fixture.start(&answer, "open a pull request");
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let workspace = fixture.workspace.clone();
    fixture
        .service
        .watch_pull_request(&workspace, None, 7, "https://github.com/o/r/pull/7")
        .unwrap();
    (fixture, session)
}

#[test]
fn news_on_a_watched_pull_request_wakes_its_conversation_once() {
    let (mut fixture, session) = watching();
    let shown = watch_shown(&mut fixture).unwrap();
    assert_eq!((shown.number, shown.ended), (7, None));
    assert_eq!(shown.session, session);

    let plan = next_read(&mut fixture);
    fixture.service.take_watch(plan, Ok(watched(1, None)));
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let sent = prompts(&mut fixture, &session);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].contains("CI / test"), "{}", sent[1]);

    // The same read again says nothing, also after a restart.
    fixture.restart();
    let plan = next_read(&mut fixture);
    fixture.service.take_watch(plan, Ok(watched(1, None)));
    assert_eq!(prompts(&mut fixture, &session).len(), 2);

    // Merged: nothing more to watch, and the listing says why.
    let plan = next_read(&mut fixture);
    let merged = ginka_core::pr_watch::Reading {
        over: Some(ginka_protocol::model::WatchEnd::Merged),
        ..Default::default()
    };
    fixture.service.take_watch(plan, Ok(merged));
    assert!(fixture.service.watch_plan().is_empty());
    assert_eq!(
        watch_shown(&mut fixture).unwrap().ended,
        Some(ginka_protocol::model::WatchEnd::Merged)
    );
    assert_eq!(prompts(&mut fixture, &session).len(), 2);
}

#[test]
fn a_read_that_lost_its_watch_meanwhile_wakes_nobody() {
    let (mut fixture, session) = watching();
    let plan = next_read(&mut fixture);
    fixture.ask(Request::WatchPullRequest {
        workspace: fixture.workspace.clone(),
        watch: false,
        session: None,
    });
    assert_eq!(watch_shown(&mut fixture), None);
    fixture.service.take_watch(plan, Ok(watched(1, None)));
    assert_eq!(prompts(&mut fixture, &session).len(), 1);
}

#[test]
fn stopping_the_conversation_or_archiving_its_workspace_ends_the_watch() {
    use ginka_protocol::model::WatchEnd;
    let (mut fixture, session) = watching();
    fixture.ask(Request::CancelSession { session });
    assert_eq!(
        watch_shown(&mut fixture).unwrap().ended,
        Some(WatchEnd::Stopped)
    );

    let (mut fixture, _) = watching();
    fixture.ask(Request::ArchiveWorkspace {
        workspace: fixture.workspace.clone(),
        archived: true,
    });
    assert!(fixture.service.watch_plan().is_empty());
    assert_eq!(
        watch_shown(&mut fixture).unwrap().ended,
        Some(WatchEnd::Archived)
    );
}

#[test]
fn a_watch_gives_up_on_endless_comments_and_on_endless_failures() {
    use ginka_core::pr_watch::{MAX_COMMENT_WAKES, MAX_FAILURES};
    use ginka_protocol::model::WatchEnd;
    let (mut fixture, session) = watching();
    let plan = next_read(&mut fixture);
    fixture.service.take_watch(plan, Ok(watched(1, None)));
    for comment in 0..=MAX_COMMENT_WAKES {
        fixture.settle(&session);
        let plan = next_read(&mut fixture);
        let reading = watched(1, Some(&format!("c{comment}")));
        fixture.service.take_watch(plan, Ok(reading));
    }
    assert_eq!(
        watch_shown(&mut fixture).unwrap().ended,
        Some(WatchEnd::OnlyComments)
    );
    assert_eq!(
        prompts(&mut fixture, &session).len() as u32,
        2 + MAX_COMMENT_WAKES
    );

    let (mut fixture, session) = watching();
    for _ in 0..MAX_FAILURES {
        let plan = next_read(&mut fixture);
        fixture
            .service
            .take_watch(plan, Err(anyhow::anyhow!("no network")));
    }
    assert_eq!(
        watch_shown(&mut fixture).unwrap().ended,
        Some(WatchEnd::Unreadable)
    );
    assert_eq!(prompts(&mut fixture, &session).len(), 1);
}

/// The fixture's project with a second repository, and a workspace with a
/// worktree of both; answers where the second one is.
fn in_two_repositories(fixture: &mut Fixture) -> (ginka_protocol::WorkspaceId, std::path::PathBuf) {
    let api = fixture.paths.root().parent().unwrap().join("api");
    support::repository(&api);
    fixture
        .service
        .handle(Request::EditProjectFolders {
            project: ProjectName("comet".into()),
            add: vec![api],
            remove: Vec::new(),
        })
        .unwrap();
    let workspace = match fixture
        .service
        .handle(Request::CreateWorkspace {
            project: ProjectName("comet".into()),
            branch: "both".into(),
            base: None,
        })
        .unwrap()
    {
        Response::Workspace { workspace } => workspace,
        other => panic!("expected workspace, got {other:?}"),
    };
    fixture.workspace = workspace.id();
    let there = &workspace.repositories[0];
    (there.id.clone(), there.path.clone())
}

#[test]
fn a_cited_conversation_reaches_the_agent_and_the_transcript_keeps_the_citation() {
    let mut fixture = Fixture::new();
    let first = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"one"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"The cart rounds twice."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one"}"#,
        ]
        .join("\n"),
        "why is the cart wrong?",
    );
    assert_eq!(fixture.settle(&first), SessionState::Finished);
    let reply = match fixture.ask(Request::SessionTranscript {
        session: first.clone(),
        after: None,
        limit: None,
    }) {
        Response::Transcript { entries } => {
            entries
                .iter()
                .find(|entry| format!("{entry:?}").contains("rounds twice"))
                .unwrap()
                .seq
        }
        other => panic!("expected a transcript, got {other:?}"),
    };
    let short = &first.0[..8];
    let prompt = format!("fix what @\"chat:Cart #{short}\" found");
    let second = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"two"}"#,
            "#read",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{stdin_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"two"}"#,
        ]
        .join("\n"),
        &prompt,
    );
    let follow_up = format!("only @chat:#{short}/{reply} then");
    fixture.ask(Request::SendMessage {
        session: second.clone(),
        text: follow_up.clone(),
    });
    assert_eq!(fixture.settle(&second), SessionState::Finished);

    let transcript = fixture.transcript(&second);
    let spoken = format!("{transcript:?}");
    assert!(spoken.contains("<conversation session="), "{spoken}");
    assert!(spoken.contains("The cart rounds twice."), "{spoken}");
    assert_eq!(
        spoken.matches("why is the cart wrong?").count(),
        1,
        "its title, and one reply is that reply alone: {spoken}"
    );
    let typed: Vec<&str> = transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(typed, [prompt.as_str(), follow_up.as_str()]);

    let titles = |fixture: &mut Fixture, query: &str| match fixture.ask(Request::FindSessions {
        query: query.into(),
        limit: None,
    }) {
        Response::Sessions { sessions } => sessions.len(),
        other => panic!("expected sessions, got {other:?}"),
    };
    assert_eq!(titles(&mut fixture, "the cart"), 1);
    assert_eq!(titles(&mut fixture, "%"), 0);
    assert_eq!(titles(&mut fixture, ""), 2);
}

#[test]
fn a_link_finds_the_checkout_and_the_conversation_it_names() {
    let mut fixture = Fixture::new();
    let root = fixture._work.path().join("orbit");
    support::repository(&root);
    let added = std::process::Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["remote", "add", "upstream", "git@github.com:Acme/Orbit.git"])
        .status();
    assert!(added.unwrap().success());
    fixture.ask(Request::AddProject {
        path: root,
        label: None,
    });
    let session = fixture.start(
        r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one"}"#,
        "hello",
    );
    fixture.settle(&session);
    let opened = |fixture: &mut Fixture, link: &str| {
        let link = link.to_string();
        match fixture.ask(Request::OpenLink { link }) {
            Response::LinkTarget { target } => target,
            other => panic!("expected a target, got {other:?}"),
        }
    };

    let here = opened(&mut fixture, "ginka://new?prompt=go&repo=acme/orbit");
    assert_eq!(here.project, Some(ProjectName("orbit".into())));
    assert_eq!(here.prompt.as_deref(), Some("go"));
    let asked = opened(&mut fixture, "ginka://new?pr=acme/orbit/7&prompt=go");
    assert_eq!(asked.prompt.as_deref(), Some("#7 go"));
    let away = opened(&mut fixture, "ginka://new?pr=acme/moon/7");
    assert_eq!(away.project, None);
    assert_eq!(away.missing_repository.as_deref(), Some("acme/moon"));
    assert_eq!(away.prompt.as_deref(), Some("acme/moon#7 "));

    let made = |fixture: &mut Fixture, session: Option<SessionId>, project: Option<&str>| {
        fixture.service.handle(Request::MakeLink {
            session,
            prompt: Some("go".into()),
            workspace: None,
            project: project.map(|name| ProjectName(name.into())),
            agent: None,
            model: None,
        })
    };
    match made(&mut fixture, None, Some("orbit")) {
        Ok(Response::Link { link }) => {
            assert_eq!(link, "ginka://new?prompt=go&repo=Acme%2FOrbit")
        }
        other => panic!("expected a link, got {other:?}"),
    }
    let Ok(Response::Link { link }) = made(&mut fixture, Some(session.clone()), None) else {
        panic!("expected a link");
    };
    let target = opened(&mut fixture, &link);
    assert_eq!(target.session, Some(session));
    assert!(target.workspace.is_some());

    let gone = "ginka://session/00000000-dead-4000-8000-000000000000";
    for refused in [gone, "https://example.com"] {
        let link = refused.to_string();
        assert!(fixture.service.handle(Request::OpenLink { link }).is_err());
    }
}

#[test]
fn a_conversation_goes_on_in_another_project_and_its_files_stay() {
    let mut fixture = Fixture::new();
    let root = fixture._work.path().join("orbit");
    support::repository(&root);
    fixture.ask(Request::AddProject {
        path: root.clone(),
        label: None,
    });
    let workspace = |fixture: &mut Fixture, project: &str, branch: &str| match fixture.ask(
        Request::CreateWorkspace {
            project: ProjectName(project.into()),
            branch: branch.into(),
            base: None,
        },
    ) {
        Response::Workspace { workspace } => workspace,
        other => panic!("expected a workspace, got {other:?}"),
    };
    let target = workspace(&mut fixture, "orbit", "landing");
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"one"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"It rounds twice."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"one"}"#,
        ]
        .join("\n"),
        "why is the cart wrong?",
    );
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    let home = fixture.workspace.clone();
    let checkpoints = |fixture: &mut Fixture, workspace: &WorkspaceId| match fixture.ask(
        Request::ListCheckpoints {
            workspace: workspace.clone(),
        },
    ) {
        Response::Checkpoints { checkpoints } => checkpoints,
        other => panic!("expected checkpoints, got {other:?}"),
    };
    let before = checkpoints(&mut fixture, &home).len();

    let moved = match fixture.ask(Request::MoveSession {
        session: session.clone(),
        workspace: target.id(),
    }) {
        Response::Session { session } => session,
        other => panic!("expected a session, got {other:?}"),
    };
    assert_eq!(moved.workspace, target.id());
    assert_eq!(moved.vendor_session_id, None);
    assert_eq!(checkpoints(&mut fixture, &home).len(), before);
    let arrival = checkpoints(&mut fixture, &target.id());
    assert_eq!(arrival.len(), 1);
    assert_eq!(arrival[0].turn, 1, "its next turn can be rewound to it");

    std::fs::write(
        &fixture.script,
        [
            r#"{"type":"system","subtype":"init","session_id":"two"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{prompt_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"two"}"#,
        ]
        .join("\n"),
    )
    .unwrap();
    fixture.ask(Request::SendMessage {
        session: session.clone(),
        text: "the same here?".into(),
    });
    fixture.wait_for(&session, |turns| turns.len() == 2);
    let spoken = format!("{:?}", fixture.transcript(&session));
    assert!(
        spoken.contains("moved here from another workspace"),
        "{spoken}"
    );
    assert!(
        spoken.contains("comet"),
        "it says where the work is: {spoken}"
    );
    assert!(spoken.contains("It rounds twice."), "{spoken}");
    assert_eq!(checkpoints(&mut fixture, &target.id()).len(), 2);
    assert_eq!(checkpoints(&mut fixture, &home).len(), before);

    // An archived place is not one to go on in, nor one that is not there.
    fixture.ask(Request::ArchiveWorkspace {
        workspace: home.clone(),
        archived: true,
    });
    for workspace in [home, WorkspaceId("orbit/none".into())] {
        let refused = fixture.service.handle(Request::MoveSession {
            session: session.clone(),
            workspace,
        });
        assert!(refused.is_err());
    }
}

#[test]
fn a_file_of_another_repository_is_sent_as_its_path_in_this_workspace() {
    let mut fixture = Fixture::new();
    let (_, api) = in_two_repositories(&mut fixture);
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"both"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"[first:{prompt}]"}]}}"#,
            "#read",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":{stdin_json}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"both"}"#,
        ]
        .join("\n"),
        "read @api:README.md first",
    );
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "then @api:README.md again".into(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Finished);

    let transcript = fixture.transcript(&session);
    let spoken = format!("{transcript:?}");
    let path = api.join("README.md");
    for sent in ["[first:read", "then"] {
        let sent = format!("{sent} @{} ", path.display());
        assert!(spoken.contains(&sent), "{sent} in {spoken}");
    }
    let typed: Vec<&str> = transcript
        .iter()
        .filter_map(|entry| match entry {
            TranscriptPayload::User { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        typed,
        ["read @api:README.md first", "then @api:README.md again"]
    );
}

/// One turn, during which `work` is done as if by the agent.
fn turn_doing(
    fixture: &mut Fixture,
    work: impl FnOnce(),
) -> Vec<ginka_protocol::model::Checkpoint> {
    let session = fixture.start(
        &[
            r#"{"type":"system","subtype":"init","session_id":"both"}"#,
            "#read",
            r#"{"type":"result","subtype":"success","is_error":false,"session_id":"both"}"#,
        ]
        .join("\n"),
        "change both",
    );
    work();
    fixture.wait_for_state(&session, SessionState::Running);
    fixture
        .service
        .handle(Request::SendMessage {
            session: session.clone(),
            text: "finish".into(),
        })
        .unwrap();
    assert_eq!(fixture.settle(&session), SessionState::Finished);
    fixture
        .checkpoints()
        .into_iter()
        .filter(|point| point.session == session)
        .collect()
}

#[test]
fn a_turn_is_undone_in_every_repository_or_in_none() {
    let mut fixture = Fixture::new();
    let (id, there) = in_two_repositories(&mut fixture);
    let here = fixture.workspace_path();
    std::fs::write(there.join("mine.txt"), "before the turn\n").unwrap();
    let points = turn_doing(&mut fixture, || {
        std::fs::write(here.join("README.md"), "agent\n").unwrap();
        std::fs::write(there.join("README.md"), "agent\n").unwrap();
        std::fs::write(there.join("new.txt"), "agent\n").unwrap();
    });
    let whole = points.iter().find(|point| point.turn == 1).unwrap();
    assert!(whole.can_undo);
    // The other repository lists its own part, with its own turn diff.
    let parts = match fixture
        .service
        .handle(Request::ListCheckpoints {
            workspace: id.clone(),
        })
        .unwrap()
    {
        Response::Checkpoints { checkpoints } => checkpoints,
        other => panic!("expected checkpoints, got {other:?}"),
    };
    let part = parts.iter().find(|point| point.turn == 1).unwrap();
    match fixture
        .service
        .handle(Request::WorkspaceChanges {
            workspace: id,
            source: ginka_protocol::model::ChangeSource::Turn {
                checkpoint: part.id.clone(),
            },
            context_lines: None,
        })
        .unwrap()
    {
        Response::Changes { changes } => assert_eq!(changes.files.len(), 2),
        other => panic!("expected changes, got {other:?}"),
    }

    // A later edit in one of them refuses it in both.
    std::fs::write(there.join("new.txt"), "edited since\n").unwrap();
    let undo = Request::UndoTurn {
        checkpoint: whole.id.clone(),
    };
    let refused = fixture.service.handle(undo.clone()).unwrap_err();
    assert!(refused.message.contains("files changed"), "{refused:?}");
    assert_eq!(
        std::fs::read_to_string(here.join("README.md")).unwrap(),
        "agent\n"
    );

    std::fs::write(there.join("new.txt"), "agent\n").unwrap();
    fixture.service.handle(undo.clone()).unwrap();
    for place in [&here, &there] {
        assert_ne!(
            std::fs::read_to_string(place.join("README.md")).unwrap(),
            "agent\n"
        );
    }
    assert!(!there.join("new.txt").exists());
    assert!(there.join("mine.txt").exists());
    fixture.service.handle(undo).unwrap_err();

    // What was undone was kept, in both, and restoring brings both back.
    let kept = fixture
        .checkpoints()
        .into_iter()
        .find(|point| point.label.starts_with("before undoing:"))
        .unwrap();
    fixture
        .service
        .handle(Request::RestoreCheckpoint {
            checkpoint: kept.id,
        })
        .unwrap();
    for file in [here.join("README.md"), there.join("new.txt")] {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "agent\n");
    }
}

#[test]
fn a_repository_the_turn_cannot_be_undone_in_keeps_the_whole_from_it() {
    let mut fixture = Fixture::new();
    let (_, there) = in_two_repositories(&mut fixture);
    let here = fixture.workspace_path();
    // An index Git cannot give back exactly.
    support::git(&there, &["update-index", "--assume-unchanged", "README.md"]);
    let points = turn_doing(&mut fixture, || {
        std::fs::write(here.join("README.md"), "agent\n").unwrap();
        std::fs::write(there.join("new.txt"), "agent\n").unwrap();
    });
    assert!(points.iter().all(|point| !point.can_undo));
    // One it left alone holds nothing up.
    let points = turn_doing(&mut fixture, || {
        std::fs::write(here.join("README.md"), "agent again\n").unwrap();
    });
    assert!(
        points
            .iter()
            .find(|point| point.turn == 1)
            .unwrap()
            .can_undo
    );
}

#[test]
fn requests_are_answered_while_a_checkpoint_is_being_taken() {
    // A snapshot takes as long as the repository is big. Here one file's
    // clean filter takes two seconds, and nothing else may wait on it.
    let mut fixture = Fixture::new();
    let worktree = fixture.workspace_path();
    support::git(&worktree, &["config", "filter.slow.clean", "sleep 2; cat"]);
    std::fs::write(worktree.join(".gitattributes"), "slow.txt filter=slow\n").unwrap();
    std::fs::write(worktree.join("slow.txt"), "slow\n").unwrap();

    let id = fixture.start(
        concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}"#,
            "\n",
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done"}"#,
            "\n",
        ),
        "go",
    );
    let mut slowest = Duration::ZERO;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let asked = Instant::now();
        let taken = fixture.checkpoints();
        slowest = slowest.max(asked.elapsed());
        if taken.iter().any(|taken| taken.turn == 1) {
            break;
        }
        assert!(Instant::now() < deadline, "no checkpoint was taken");
        std::thread::sleep(Duration::from_millis(20));
    }
    fixture.settle(&id);
    assert!(
        slowest < Duration::from_millis(1_500),
        "a request waited {slowest:?} on a snapshot"
    );
    assert!(
        fixture
            .checkpoints()
            .iter()
            .any(|taken| taken.turn == 1 && taken.has_turn_start),
        "what the turn was handed is recorded with it"
    );
}
