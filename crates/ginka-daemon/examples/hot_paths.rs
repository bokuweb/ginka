//! Time the daemon's hot paths against a seeded state directory.
//!
//! ```bash
//! cargo run --release -p ginka-daemon --example hot_paths
//! cargo run --release -p ginka-daemon --example hot_paths -- append   # one of them
//! ```
//!
//! Nothing here asserts a time: a shared machine makes a poor stopwatch. It is
//! what a claim about these paths is measured with, before and after
//! (`docs/performance.md`).

use ginka_core::service::{EventSink as _, NullSink, Service, handle_shared};
use ginka_core::{checkpoint, db, paths::Paths, session};
use ginka_daemon::hub::Hub;
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{Session, SessionState, TranscriptEntry, TranscriptPayload};
use ginka_protocol::provider::AccessMode;
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{AgentEvent, SessionId, WorkspaceId};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Files in the seeded repository.
const FILES: usize = 20_000;
/// Events appended to, and copied from, the seeded transcript.
const EVENTS: u64 = 20_000;
/// Worktrees listed beside the main one, and the files in each.
const WORKTREES: usize = 20;
const WORKTREE_FILES: usize = 2_000;

fn main() {
    let only = std::env::args().nth(1);
    let wanted = |name: &str| only.as_deref().is_none_or(|only| only == name);
    if wanted("append") {
        append();
    }
    if wanted("fork") {
        fork();
    }
    if wanted("publish") {
        publish();
    }
    if wanted("workspaces") {
        workspaces();
    }
    if wanted("checkpoint") {
        snapshots();
    }
}

fn report(what: &str, took: Duration, count: u64) {
    println!(
        "{what:<44} {:>10.1} ms {:>10.1} us each",
        took.as_secs_f64() * 1e3,
        took.as_secs_f64() * 1e6 / count as f64
    );
}

fn stored(id: &str) -> Session {
    Session {
        id: SessionId(id.into()),
        workspace: WorkspaceId("comet/harbor".into()),
        agent: "claude".into(),
        account: ginka_protocol::AccountId("claude".into()),
        model: None,
        reasoning_effort: None,
        service_tier: None,
        state: SessionState::Running,
        title: None,
        summary: None,
        vendor_session_id: None,
        access_mode: AccessMode::Ask,
        origin: None,
        side_of: None,
        created_at: 1,
        updated_at: 1,
    }
}

fn delta(index: u64) -> TranscriptPayload {
    TranscriptPayload::Agent {
        event: AgentEvent::TextDelta {
            text: format!("word {index} of a streamed answer "),
        },
    }
}

/// What every streamed token costs before it is pushed to a window.
fn append() {
    let home = tempfile::tempdir().unwrap();
    let conn = db::open(&home.path().join("ginka.db")).unwrap();
    let session = stored("s-1");
    session::insert(&conn, &session).unwrap();
    let started = Instant::now();
    for index in 0..EVENTS {
        session::append(&conn, &session.id, &delta(index), index as i64).unwrap();
    }
    report("append a streamed event", started.elapsed(), EVENTS);

    let started = Instant::now();
    for _ in 0..20 {
        session::turns_completed(&conn, &session.id).unwrap();
    }
    report("count a session's turns", started.elapsed(), 20);
}

/// Forking a conversation copies its transcript with the service held.
fn fork() {
    let home = tempfile::tempdir().unwrap();
    let conn = db::open(&home.path().join("ginka.db")).unwrap();
    session::insert(&conn, &stored("s-1")).unwrap();
    session::insert(&conn, &stored("s-2")).unwrap();
    let (from, into) = (SessionId("s-1".into()), SessionId("s-2".into()));
    conn.execute_batch("BEGIN").unwrap();
    for index in 0..EVENTS {
        session::append(&conn, &from, &delta(index), index as i64).unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    let started = Instant::now();
    session::copy_transcript(&conn, &from, &into, None).unwrap();
    report("copy a transcript, per event", started.elapsed(), EVENTS);
}

/// Fanning one event out to the clients, each draining as it arrives.
fn publish() {
    let hub = Hub::new(1024);
    let clients: Vec<_> = (0..4).map(|_| hub.subscribe()).collect();
    let text = "x".repeat(4096);
    let started = Instant::now();
    for seq in 0..EVENTS {
        hub.emit(DaemonEvent::SessionEvent {
            session: SessionId("s-1".into()),
            entry: TranscriptEntry {
                seq,
                at: 0,
                payload: TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta { text: text.clone() },
                },
            },
        });
        for client in &clients {
            client.try_next().unwrap();
        }
    }
    report(
        "publish a 4 KB event to 4 clients",
        started.elapsed(),
        EVENTS,
    );
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=bench", "-c", "user.email=bench@localhost"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The list every window asks for when something in it may have changed.
fn workspaces() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("comet");
    std::fs::create_dir_all(&root).unwrap();
    for index in 0..WORKTREE_FILES {
        std::fs::write(root.join(format!("f{index}.rs")), format!("{index}\n")).unwrap();
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "seed"]);
    for index in 0..WORKTREES {
        let path = home.path().join(format!("w{index}"));
        let branch = format!("topic-{index}");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                path.to_str().unwrap(),
                "-b",
                &branch,
            ],
        );
    }
    let mut service = Service::new(
        Paths::with_root(home.path().join("state")),
        db::open(&home.path().join("ginka.db")).unwrap(),
        Arc::new(NullSink),
    );
    service
        .handle(Request::AddProject {
            path: root,
            label: None,
        })
        .unwrap();
    let service = Mutex::new(service);
    for _ in 0..4 {
        let started = Instant::now();
        let answer = handle_shared(&service, Request::ListWorkspaces { project: None }).unwrap();
        let Response::Workspaces { workspaces } = answer else {
            panic!("{answer:?}");
        };
        report(
            &format!("list {} workspaces", workspaces.len()),
            started.elapsed(),
            1,
        );
    }
}

/// The worktree snapshots either side of a turn, in a linked worktree.
fn snapshots() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("comet");
    for index in 0..FILES {
        let dir = root.join(format!("d{:03}", index / 100));
        if index % 100 == 0 {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let line = format!("pub const VALUE_{index}: usize = {index};\n");
        std::fs::write(dir.join(format!("f{index}.rs")), line.repeat(200)).unwrap();
    }
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "seed"]);
    let worktree = home.path().join("harbor");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            worktree.to_str().unwrap(),
            "-b",
            "harbor",
        ],
    );

    // What the daemon's status poll does every minute. Until the first one,
    // git distrusts every file written in the same second as the index and
    // reads it again, so a brand-new worktree is slower than this.
    std::thread::sleep(Duration::from_millis(1_100));
    git(&worktree, &["status", "--porcelain"]);

    let conn = db::open(&home.path().join("ginka.db")).unwrap();
    let session = stored("s-1");
    session::insert(&conn, &session).unwrap();
    for turn in 1..=3u32 {
        std::fs::write(worktree.join("d000/f1.rs"), format!("turn {turn}\n")).unwrap();
        let started = Instant::now();
        let start = checkpoint::begin(&worktree, &session.id, turn);
        report("snapshot before a turn", started.elapsed(), 1);
        if let Err(error) = &start {
            println!("  failed: {error:#}");
        }
        let started = Instant::now();
        checkpoint::take(
            &conn,
            &worktree,
            checkpoint::TurnRef {
                workspace: &session.workspace,
                session: &session.id,
                turn,
            },
            "turn",
            start.as_ref().ok(),
            i64::from(turn),
        )
        .unwrap();
        report("checkpoint after a turn", started.elapsed(), 1);
    }
}
