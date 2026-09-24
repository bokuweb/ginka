//! Scheduled jobs through the service, against a scripted agent and a clock
//! the test moves by hand.

mod support;

use ginka_core::driver::{Registry, claude::ClaudeDriver};
use ginka_core::service::{EventSink, Service};
use ginka_core::{Paths, db};
use ginka_protocol::ProjectName;
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{
    CronJob, CronJobSpec, CronRun, CronRunState, CronScope, CronVia, SessionState,
};
use ginka_protocol::provider::AccessMode;
use ginka_protocol::rpc::{Request, Response};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Recorder(Mutex<Vec<DaemonEvent>>);

impl EventSink for Recorder {
    fn emit(&self, event: DaemonEvent) {
        self.0.lock().unwrap().push(event);
    }
}

struct Fixture {
    service: Service,
    recorder: Arc<Recorder>,
    /// While it exists, the agent does not finish its turn.
    hold: PathBuf,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("state"));
        paths.ensure().unwrap();
        let hold = dir.path().join("hold");
        let agent = dir.path().join("agent");
        let result = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"v-1"}"#;
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\nwhile [ -e '{}' ]; do sleep 0.05; done\necho '{result}'\n",
                hold.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut drivers = Registry::with_defaults();
        drivers.insert(Arc::new(ClaudeDriver::with_program(
            agent.to_string_lossy(),
        )));
        let recorder = Arc::new(Recorder::default());
        let mut service = Service::new(paths, db::open_in_memory().unwrap(), recorder.clone())
            .with_drivers(drivers);
        let root = dir.path().join("comet");
        support::repository(&root);
        service
            .handle(Request::AddProject {
                path: root.clone(),
                label: None,
            })
            .unwrap();
        Self {
            service,
            recorder,
            hold,
            root,
            _dir: dir,
        }
    }

    fn save(&mut self, via: CronVia, body: &str) -> CronJob {
        match self.service.handle(Request::SaveCronJob {
            id: None,
            spec: spec(via, body),
        }) {
            Ok(Response::CronJob { job }) => job,
            other => panic!("expected a job, got {other:?}"),
        }
    }

    fn runs(&mut self, job: &CronJob) -> Vec<CronRun> {
        match self
            .service
            .handle(Request::CronRuns { id: job.id.clone() })
        {
            Ok(Response::CronRuns { runs }) => runs,
            other => panic!("expected runs, got {other:?}"),
        }
    }

    fn until_over(&mut self, job: &CronJob) -> CronRun {
        let started = Instant::now();
        loop {
            let run = self.runs(job).remove(0);
            if run.state != CronRunState::Running {
                return run;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{run:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn spec(via: CronVia, body: &str) -> CronJobSpec {
    CronJobSpec {
        name: "Nightly".into(),
        schedule: "* * * * *".into(),
        scope: CronScope::Project {
            project: ProjectName("comet".into()),
        },
        via,
        body: body.into(),
        agent: "claude".into(),
        model: None,
        access_mode: AccessMode::ReadOnly,
    }
}

#[test]
fn a_due_prompt_starts_a_new_conversation_each_time_and_never_overlaps() {
    let mut fixture = Fixture::new();
    std::fs::write(&fixture.hold, "").unwrap();
    let job = fixture.save(CronVia::Chat, "check the build");
    let due = job.next_run.unwrap();

    fixture.service.tick_cron(due - 1);
    assert!(fixture.runs(&job).is_empty());
    fixture.recorder.0.lock().unwrap().clear();
    fixture.service.tick_cron(due);
    assert!(
        fixture
            .recorder
            .0
            .lock()
            .unwrap()
            .contains(&DaemonEvent::CronChanged)
    );
    let first = fixture.runs(&job).remove(0);
    assert_eq!(first.state, CronRunState::Running);
    assert_eq!(first.at, due);

    fixture.service.tick_cron(due + 60);
    let runs = fixture.runs(&job);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].state, CronRunState::Skipped);

    std::fs::remove_file(&fixture.hold).unwrap();
    let started = Instant::now();
    while fixture.runs(&job)[1].state == CronRunState::Running {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(fixture.runs(&job)[1].state, CronRunState::Succeeded);

    fixture.service.tick_cron(due + 120);
    let third = fixture.until_over(&job);
    assert_eq!(third.state, CronRunState::Succeeded);
    assert_ne!(third.session, first.session);
    match fixture.service.handle(Request::ListSessions {
        workspace: None,
        origin: None,
    }) {
        Ok(Response::Sessions { sessions }) => {
            assert_eq!(sessions.len(), 2);
            for session in sessions {
                assert_eq!(session.access_mode, AccessMode::ReadOnly);
                assert_eq!(session.state, SessionState::Finished);
            }
        }
        other => panic!("expected sessions, got {other:?}"),
    }
}

#[test]
fn a_run_slept_through_is_written_down_and_not_run_late() {
    let mut fixture = Fixture::new();
    let job = fixture.save(CronVia::Chat, "check the build");
    let due = job.next_run.unwrap();
    fixture.service.tick_cron(due + 3_600);
    let runs = fixture.runs(&job);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, CronRunState::Missed);
    assert_eq!(runs[0].session, None);
}

#[test]
fn a_command_runs_in_the_checkout_and_its_exit_status_is_the_outcome() {
    let mut fixture = Fixture::new();
    let good = fixture.save(CronVia::Terminal, "echo ran > .cron-ran # note");
    let bad = fixture.save(CronVia::Terminal, "exit 3");
    for job in [&good, &bad] {
        let run = match fixture
            .service
            .handle(Request::RunCronJob { id: job.id.clone() })
        {
            Ok(Response::CronRun { run }) => run,
            other => panic!("expected a run, got {other:?}"),
        };
        assert!(run.terminal.is_some(), "{run:?}");
    }
    // Looked at late, as the daemon's clock does: it ended when the command
    // did, not when somebody looked.
    let started = Instant::now();
    while !fixture.root.join(".cron-ran").is_file() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(25));
    }
    let over = chrono::Utc::now().timestamp();
    std::thread::sleep(Duration::from_millis(3_100));
    let done = fixture.until_over(&good);
    assert_eq!(done.state, CronRunState::Succeeded);
    assert!(done.ended_at.unwrap() <= over + 1, "{done:?}, over at {over}");
    assert!(fixture.root.join(".cron-ran").is_file());
    let failed = fixture.until_over(&bad);
    assert_eq!(failed.state, CronRunState::Failed);
    assert_eq!(failed.detail.as_deref(), Some("exit 3"));

    // The output stays to be read, until the job runs again.
    let old = failed.terminal.unwrap();
    let history = |fixture: &mut Fixture, terminal| {
        fixture
            .service
            .handle(Request::TerminalHistory { terminal })
    };
    assert!(history(&mut fixture, old.clone()).is_ok());
    fixture
        .service
        .handle(Request::RunCronJob { id: bad.id.clone() })
        .unwrap();
    assert!(history(&mut fixture, old).is_err());
    fixture.until_over(&bad);
}

#[test]
fn a_job_that_could_never_run_is_refused_and_one_that_no_longer_can_says_why() {
    let mut fixture = Fixture::new();
    let mut nowhere = spec(CronVia::Chat, "go");
    nowhere.scope = CronScope::Project {
        project: ProjectName("nope".into()),
    };
    let mut nobody = spec(CronVia::Chat, "go");
    nobody.agent = "nobody".into();
    for spec in [nowhere, nobody] {
        assert!(
            fixture
                .service
                .handle(Request::SaveCronJob { id: None, spec })
                .is_err()
        );
    }

    let job = fixture.save(CronVia::Chat, "go");
    fixture
        .service
        .handle(Request::RemoveProject {
            project: ProjectName("comet".into()),
        })
        .unwrap();
    fixture.service.tick_cron(job.next_run.unwrap());
    let run = fixture.runs(&job).remove(0);
    assert_eq!(run.state, CronRunState::Failed);
    assert!(run.detail.unwrap().contains("comet"));
    assert!(
        fixture
            .service
            .handle(Request::RunCronJob { id: "nope".into() })
            .is_err()
    );
}
