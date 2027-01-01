//! Each agent reached over ACP, against what its own CLI said.
//!
//! The recordings in `fixtures/acp` are the agents' half of a turn, taken
//! from the published CLIs with a stand-in model behind them and with paths
//! and catalogues cut: Copilot 1.0.129, Grok 1.0.122, Kimi 2.9.1 and Qwen
//! Code 0.36.0. In each the agent asks to run [`COMMAND`], is allowed to, and
//! says "All done."

use ginka_core::driver::acp::AcpDriver;
use ginka_core::driver::{ActivityKind, AgentDriver, ParseState, SessionSpec};
use ginka_protocol::AgentEvent;
use ginka_protocol::model::SessionState;
use ginka_protocol::provider::AccessMode;
use serde_json::Value;

/// What the stand-in model asked every agent to run.
const COMMAND: &str = "git init -q sub && echo made > made-by-agent && echo made";

/// An agent, and what this driver should make of it.
struct Agent {
    driver: AcpDriver,
    args: &'static [&'static str],
    version: (&'static str, &'static str),
    allow: &'static str,
    login: &'static str,
    failure: &'static str,
}

fn agents() -> Vec<Agent> {
    vec![
        Agent {
            driver: AcpDriver::copilot(),
            args: &["--acp"],
            version: (
                "GitHub Copilot CLI 1.0.129.\nRun 'copilot update' to check for updates.",
                "1.0.129",
            ),
            allow: "Allow once",
            login: "copilot login",
            failure: "Error: 400 the stub exploded",
        },
        Agent {
            driver: AcpDriver::grok(),
            args: &["agent", "--no-leader", "stdio"],
            version: ("grok 1.0.122 (6601fc1d2a9d)", "1.0.122"),
            allow: "Yes, proceed",
            login: "grok login",
            failure: "API error (status 400 Bad Request): invalid_request_error: the stub exploded",
        },
        Agent {
            driver: AcpDriver::kimi(),
            args: &["acp"],
            version: ("2.9.1", "2.9.1"),
            allow: "Approve once",
            login: "kimi login",
            failure: "the stub exploded",
        },
        Agent {
            driver: AcpDriver::qwen(),
            // Left alone it starts in a mode where a model decides what
            // needs no asking.
            args: &["--acp", "--approval-mode", "default"],
            version: ("0.36.0", "0.36.0"),
            allow: "Allow",
            login: "qwen",
            failure: "400 the stub exploded",
        },
    ]
}

/// What one recorded turn came to.
#[derive(Default)]
struct Turn {
    events: Vec<AgentEvent>,
    sent: Vec<Value>,
}

/// Play a recording to `driver`, answering what it asks with `answer`.
fn play(driver: &AcpDriver, recording: &str, access: AccessMode, answer: &str) -> Turn {
    let path = format!(
        "{}/tests/fixtures/acp/{}-{recording}.jsonl",
        env!("CARGO_MANIFEST_DIR"),
        driver.id()
    );
    let lines = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let spec = SessionSpec::new("/work", "Make a file").with_access_mode(access);
    let mut state = ParseState::default();
    let mut turn = Turn::default();
    let parse = |line: &str| serde_json::from_str::<Value>(line).unwrap();
    turn.sent.extend(
        driver
            .begin(&spec, None, &mut state)
            .iter()
            .map(|l| parse(l)),
    );
    for line in lines.lines() {
        let events = driver.parse_line(line, &mut state);
        turn.sent.extend(state.outbox.drain(..).map(|l| parse(&l)));
        for event in &events {
            if let AgentEvent::AskUser { id, .. } = event {
                turn.sent
                    .push(parse(&driver.encode_response(id, answer).unwrap()));
            }
        }
        turn.events.extend(events);
    }
    assert_eq!(state.unrecognized, 0, "{}", driver.id());
    turn
}

fn said(turn: &Turn) -> String {
    turn.events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn ending(turn: &Turn) -> (SessionState, Option<String>) {
    match turn.events.last() {
        Some(AgentEvent::SessionResult { state, summary }) => (*state, summary.clone()),
        other => panic!("the turn did not end: {other:?}"),
    }
}

fn option_chosen(turn: &Turn) -> Option<&str> {
    turn.sent
        .iter()
        .find_map(|line| line.pointer("/result/outcome/optionId")?.as_str())
}

#[test]
fn each_agent_is_started_and_read_the_way_its_cli_works() {
    for agent in agents() {
        let command = agent
            .driver
            .start_command(&SessionSpec::new("/work", "hello"));
        assert_eq!(command.program, agent.driver.id());
        assert_eq!(command.args, agent.args);
        assert_eq!(
            agent.driver.parse_version(agent.version.0).as_deref(),
            Some(agent.version.1)
        );
    }
}

#[test]
fn a_recorded_turn_asks_runs_and_ends() {
    for agent in agents() {
        let name = agent.driver.id();
        let turn = play(&agent.driver, "turn", AccessMode::Ask, agent.allow);

        // What is being allowed is in front of the reader, whole.
        let questions: Vec<_> = turn
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::AskUser {
                    question, options, ..
                } => Some((question, options)),
                _ => None,
            })
            .collect();
        let [(question, options)] = &questions[..] else {
            panic!("{name}: expected one question, got {questions:?}");
        };
        assert!(question.contains(COMMAND), "{name}: {question}");
        assert!(options.iter().any(|option| option == agent.allow), "{name}");
        assert!(option_chosen(&turn).is_some(), "{name}");

        // However the agent first announced the call, it reads as the command.
        let call = turn.events.iter().rev().find_map(|event| match event {
            AgentEvent::ToolCall { activity } => Some(activity),
            _ => None,
        });
        let call = call.unwrap_or_else(|| panic!("{name}: no call"));
        assert_eq!(call.kind, ActivityKind::Command, "{name}");
        assert_eq!(call.title, COMMAND, "{name}");
        let result = turn.events.iter().find_map(|event| match event {
            AgentEvent::ToolResult { activity } => Some(activity),
            _ => None,
        });
        let result = result.unwrap_or_else(|| panic!("{name}: no result"));
        assert!(!result.failed, "{name}");
        assert!(result.detail.as_deref().unwrap().contains("made"), "{name}");

        assert_eq!(said(&turn), "All done.", "{name}");
        assert_eq!(ending(&turn), (SessionState::Finished, None), "{name}");
    }
}

#[test]
fn in_auto_the_narrowest_allowance_is_given() {
    for agent in agents() {
        let name = agent.driver.id();
        let turn = play(&agent.driver, "turn", AccessMode::Auto, "");
        assert!(
            !turn
                .events
                .iter()
                .any(|event| matches!(event, AgentEvent::AskUser { .. })),
            "{name}"
        );
        let once = option_chosen(&turn).unwrap();
        assert!(once.contains("once"), "{name}: {once}");
    }
}

#[test]
fn a_turn_that_fails_says_why() {
    for agent in agents() {
        let name = agent.driver.id();
        let turn = play(&agent.driver, "failure", AccessMode::Ask, "");
        let (state, summary) = ending(&turn);
        if name == "copilot" {
            // Copilot tells the reader and ends the turn as usual.
            assert_eq!(said(&turn), agent.failure);
            continue;
        }
        assert_eq!(state, SessionState::Failed, "{name}");
        assert_eq!(summary.as_deref(), Some(agent.failure), "{name}");
    }
}

#[test]
fn an_agent_that_is_signed_out_says_how_to_sign_in() {
    for agent in agents() {
        let name = agent.driver.id();
        let turn = play(&agent.driver, "signed-out", AccessMode::Ask, "");
        let (state, summary) = ending(&turn);
        assert_eq!(state, SessionState::Failed, "{name}");
        let summary = summary.unwrap();
        assert!(
            summary.starts_with("Authentication required")
                && summary.contains(&format!("`{}`", agent.login)),
            "{name}: {summary}"
        );
    }
}
