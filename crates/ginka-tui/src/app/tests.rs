use super::*;
use ginka_protocol::{AgentEvent, TranscriptPayload};
use serde_json::json;

fn id(id: &str) -> SessionId {
    SessionId(id.into())
}

fn session(name: &str, state: &str) -> Session {
    serde_json::from_value(json!({
        "id": name, "workspace": "ginka/main", "agent": "claude", "account": "claude",
        "model": null, "state": state, "title": format!("title of {name}"),
        "summary": null, "vendor_session_id": null, "created_at": 0, "updated_at": 0,
    }))
    .unwrap()
}

fn entry(seq: u64, event: AgentEvent) -> TranscriptEntry {
    TranscriptEntry {
        seq,
        at: 0,
        payload: TranscriptPayload::Agent { event },
    }
}

fn text(seq: u64, text: &str) -> TranscriptEntry {
    entry(seq, AgentEvent::TextDelta { text: text.into() })
}

fn pushed(session: &str, entry: TranscriptEntry) -> Event {
    Event::Daemon(vec![DaemonEvent::SessionEvent {
        session: id(session),
        entry,
    }])
}

fn press(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn control(character: char) -> Event {
    Event::Key(KeyEvent::new(
        KeyCode::Char(character),
        KeyModifiers::CONTROL,
    ))
}

fn read(session: &str, entries: Vec<TranscriptEntry>) -> Event {
    Event::Transcript {
        session: id(session),
        result: Ok(entries),
    }
}

/// Connected, with two sessions, `a` open and the composer focused.
fn app(state: &str) -> App {
    let mut app = App::new((100, 20), None, None);
    app.handle(Event::Connected);
    app.handle(Event::Sessions(vec![
        session("a", state),
        session("b", "idle"),
    ]));
    app.handle(read("a", vec![text(1, "hello")]));
    app.handle(press(KeyCode::Enter));
    app
}

fn screen(app: &mut App) -> String {
    sanitize(&app.frame().rows.join("\n"))
}

#[test]
fn the_newest_session_opens_and_is_drawn() {
    let mut app = app("idle");
    let shown = screen(&mut app);
    for expected in ["title of a", "title of b", "ginka/main · claude", "hello"] {
        assert!(shown.contains(expected), "{expected} is missing:\n{shown}");
    }
}

#[test]
fn every_frame_fills_the_screen_exactly() {
    for size in [(100, 20), (80, 8), (60, 30), (20, 8), (10, 3), (0, 0)] {
        for focus in [Focus::List, Focus::Composer] {
            let mut app = app("running");
            app.focus = focus;
            app.handle(Event::Paste(
                "とても長い\n下書き\n\n\n\n\n\n\n終わり".into(),
            ));
            app.handle(Event::Resize(size.0, size.1));
            let frame = app.frame();
            assert_eq!(frame.rows.len(), size.1 as usize, "{size:?}");
            for row in &frame.rows {
                assert!(width(&sanitize(row)) <= size.0 as usize, "{size:?} {row:?}");
            }
            if let Some((x, y)) = frame.cursor {
                assert!(x < size.0 && y < size.1, "{size:?} cursor at {x},{y}");
            }
        }
    }
}

#[test]
fn a_pasted_newline_does_not_send() {
    let mut app = app("idle");
    assert!(app.handle(Event::Paste("one\rtwo".into())).is_empty());
    assert_eq!(app.composer.text(), "one\ntwo");
    assert_eq!(
        app.handle(press(KeyCode::Enter)),
        [Effect::Send {
            session: id("a"),
            text: "one\ntwo".into()
        }]
    );
    assert_eq!(app.composer.text(), "");
}

#[test]
fn a_refused_message_comes_back_to_the_draft_it_left() {
    let mut app = app("idle");
    app.handle(Event::Paste("for a".into()));
    app.handle(press(KeyCode::Enter));
    app.handle(press(KeyCode::Tab));
    app.handle(press(KeyCode::Down));
    app.handle(press(KeyCode::Enter));
    app.handle(Event::Sent {
        session: id("a"),
        text: "for a".into(),
        error: Some("no".into()),
    });
    assert!(app.is_open(&id("b")));
    assert_eq!(app.composer.text(), "", "b's draft is its own");
    app.handle(press(KeyCode::Tab));
    app.handle(press(KeyCode::Up));
    app.handle(press(KeyCode::Enter));
    assert_eq!(app.composer.text(), "for a");
}

#[test]
fn nothing_is_sent_while_disconnected() {
    let mut app = app("idle");
    app.handle(Event::Disconnected { stopped: false });
    app.handle(Event::Paste("hi".into()));
    assert!(app.handle(press(KeyCode::Enter)).is_empty());
    assert_eq!(app.composer.text(), "hi");
}

#[test]
fn an_open_question_is_answered_rather_than_followed_up() {
    let mut app = app("awaiting_input");
    app.handle(pushed(
        "a",
        entry(
            2,
            AgentEvent::AskUser {
                id: "q1".into(),
                question: "Which?".into(),
                options: vec!["left".into()],
                questions: Vec::new(),
            },
        ),
    ));
    app.handle(Event::Paste("left".into()));
    assert_eq!(
        app.handle(press(KeyCode::Enter)),
        [Effect::Respond {
            session: id("a"),
            request_id: "q1".into(),
            text: "left".into()
        }]
    );
}

#[test]
fn stop_applies_only_to_a_working_agent() {
    assert!(app("idle").handle(control('x')).is_empty());
    assert_eq!(
        app("running").handle(control('x')),
        [Effect::Cancel(id("a"))]
    );
    assert!(app("running").handle(press(KeyCode::Esc)).is_empty());
}

#[test]
fn a_gap_rereads_from_the_cursor_once() {
    let mut app = app("running");
    let reread = app.handle(pushed("a", text(5, "late")));
    assert!(reread.contains(&Effect::LoadTranscript {
        session: id("a"),
        after: 1
    }));
    // Another push past the gap waits for that read, and is then fetched.
    assert!(app.handle(pushed("a", text(6, "later"))).is_empty());
    let again = app.handle(read("a", (2..=5).map(|seq| text(seq, ".")).collect()));
    assert!(again.contains(&Effect::LoadTranscript {
        session: id("a"),
        after: 5
    }));
    assert!(app.handle(read("a", vec![text(6, "end")])).is_empty());
    assert!(screen(&mut app).contains("end"));
}

#[test]
fn a_removed_session_closes_and_the_next_one_opens() {
    let mut app = app("idle");
    app.handle(Event::Sessions(vec![session("b", "idle")]));
    assert!(app.is_open(&id("b")));
}

#[test]
fn a_named_session_opens_and_an_unknown_one_is_reported() {
    for (name, opened) in [("b", "b"), ("nope", "a")] {
        let mut app = App::new((100, 20), None, Some(id(name)));
        app.handle(Event::Connected);
        app.handle(Event::Sessions(vec![
            session("a", "idle"),
            session("b", "idle"),
        ]));
        assert!(app.is_open(&id(opened)));
        assert_eq!(
            screen(&mut app).contains("No session with id"),
            name == "nope"
        );
    }
}

#[test]
fn a_form_short_of_answers_keeps_the_draft_and_says_why() {
    let question = |text: &str| ginka_protocol::question::Question {
        header: None,
        question: text.into(),
        options: Vec::new(),
        multi_select: false,
    };
    let mut app = app("awaiting_input");
    app.handle(pushed(
        "a",
        entry(
            2,
            AgentEvent::AskUser {
                id: "q1".into(),
                question: "One?\nTwo?".into(),
                options: Vec::new(),
                questions: vec![question("One?"), question("Two?")],
            },
        ),
    ));
    app.handle(Event::Paste("first".into()));
    assert!(app.handle(press(KeyCode::Enter)).is_empty());
    assert_eq!(app.composer.text(), "first");
    assert!(app.error.is_some());
    app.handle(Event::Paste("\nsecond".into()));
    assert!(matches!(
        app.handle(press(KeyCode::Enter)).as_slice(),
        [Effect::Respond { text, .. }] if text.contains("second")
    ));
}

#[test]
fn the_option_that_was_picked_is_ticked() {
    let mut app = app("awaiting_input");
    app.handle(pushed(
        "a",
        entry(
            2,
            AgentEvent::AskUser {
                id: "q1".into(),
                question: "Run it?".into(),
                options: vec!["Allow".into(), "Deny".into()],
                questions: Vec::new(),
            },
        ),
    ));
    assert!(screen(&mut app).contains("2. Deny"));
    app.handle(pushed(
        "a",
        TranscriptEntry {
            seq: 3,
            at: 0,
            payload: TranscriptPayload::Response {
                request_id: "q1".into(),
                text: "Allow".into(),
            },
        },
    ));
    assert!(screen(&mut app).contains("✓ 1. Allow"));
}

#[test]
fn the_list_says_which_machine_it_is() {
    let mut app = App::new((100, 20), Some("gaming-pc".into()), None);
    app.handle(Event::Connected);
    assert!(screen(&mut app).contains("gaming-pc"));
}
