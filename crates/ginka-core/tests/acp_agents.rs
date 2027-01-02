//! Each agent reached over ACP, against what its own CLI said.
//!
//! The recordings in `fixtures/acp` are the agents' half of a turn, taken
//! from the published CLIs with a stand-in model behind them and with paths
//! and catalogues cut: Copilot 1.0.129, Grok 1.0.122, Kimi 2.9.1 and Qwen
//! Code 0.36.0. In each the agent asks to run [`COMMAND`], is allowed to, and
//! says "All done." The `-models` ones, OpenCode 1.19.6's and Gemini 0.74.1's
//! among them, are a model and then a reasoning level being chosen.

use ginka_core::driver::acp::AcpDriver;
use ginka_core::driver::{ActivityKind, AgentDriver, ParseState, SessionSpec};
use ginka_protocol::AgentEvent;
use ginka_protocol::model::SessionState;
use ginka_protocol::provider::{AccessMode, ProviderModel};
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
    models: Vec<ProviderModel>,
}

/// Play a recording to `driver`, answering what it asks with `answer`.
fn play(driver: &AcpDriver, recording: &str, access: AccessMode, answer: &str) -> Turn {
    let spec = SessionSpec::new("/work", "Make a file").with_access_mode(access);
    play_with(driver, recording, &spec, answer)
}

/// The same, with the session asking for what `spec` says.
fn play_with(driver: &AcpDriver, recording: &str, spec: &SessionSpec, answer: &str) -> Turn {
    let path = format!(
        "{}/tests/fixtures/acp/{}-{recording}.jsonl",
        env!("CARGO_MANIFEST_DIR"),
        driver.id()
    );
    let lines = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let mut state = ParseState::default();
    let mut turn = Turn::default();
    let parse = |line: &str| serde_json::from_str::<Value>(line).unwrap();
    turn.sent.extend(
        driver
            .begin(spec, None, &mut state)
            .iter()
            .map(|l| parse(l)),
    );
    for line in lines.lines() {
        let events = driver.parse_line(line, &mut state);
        if let Some(seen) = state.seen_models.take() {
            turn.models = seen.onto(&turn.models);
        }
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

#[test]
fn a_model_and_a_level_are_chosen_the_way_each_agent_takes_them() {
    // What is asked for; what the agent is sent; the default it reported and
    // the levels it has for the model chosen.
    let option = |id: &str, value: &str| (format!("configId={id}"), value.to_string());
    let cases = [
        (
            AcpDriver::grok(),
            ("grok-4.6", Some("low")),
            vec![
                option("model", "grok-4.6"),
                option("reasoning_effort", "low"),
            ],
            ("stub", vec!["xhigh", "high", "medium", "low"]),
        ),
        (
            AcpDriver::kimi(),
            ("stub/two", Some("on")),
            vec![option("model", "stub/two"), option("thinking", "on")],
            ("stub/one", vec!["off", "on"]),
        ),
        (
            AcpDriver::qwen(),
            ("stub2(openai)", Some("low")),
            vec![
                option("model", "stub2(openai)"),
                option("reasoning_effort", "low"),
            ],
            (
                "stub(openai)",
                vec!["none", "default", "low", "medium", "high", "xhigh", "max"],
            ),
        ),
        (
            // Already at the level asked for, so it is not told.
            AcpDriver::opencode(),
            ("stub/stub2", Some("low")),
            vec![option("model", "stub/stub2")],
            ("stub/stub", vec!["low", "medium", "high", "default"]),
        ),
        (
            AcpDriver::gemini(),
            ("gemini-2.5-pro", None),
            vec![("set_model".to_string(), "gemini-2.5-pro".to_string())],
            ("auto", vec![]),
        ),
    ];
    for (driver, (model, effort), expected, (default, levels)) in cases {
        let name = driver.id();
        let spec = SessionSpec::new("/work", "Make a file")
            .with_model(Some(model.into()))
            .with_reasoning_effort(effort.map(str::to_string));
        let turn = play_with(&driver, "models", &spec, "");
        let sent: Vec<(String, String)> = turn
            .sent
            .iter()
            .filter_map(|line| {
                let params = &line["params"];
                match line["method"].as_str()? {
                    "session/set_config_option" => Some((
                        format!("configId={}", params["configId"].as_str()?),
                        params["value"].as_str()?.to_string(),
                    )),
                    "session/set_model" => {
                        Some(("set_model".into(), params["modelId"].as_str()?.to_string()))
                    }
                    _ => None,
                }
            })
            .collect();
        assert_eq!(sent, expected, "{name}");

        let found = turn.models.iter().find(|known| known.id == model).unwrap();
        let known: Vec<&str> = found
            .reasoning_efforts
            .iter()
            .map(|effort| effort.id.as_str())
            .collect();
        assert_eq!(known, levels, "{name}");
        let defaults: Vec<&str> = turn
            .models
            .iter()
            .filter(|model| model.is_default)
            .map(|model| model.id.as_str())
            .collect();
        assert_eq!(defaults, [default], "{name}");
    }
}

#[test]
fn the_prompt_waits_until_the_model_is_set() {
    let prompted = |turn: &Turn| {
        turn.sent
            .iter()
            .any(|line| line["method"] == "session/prompt")
    };
    let asking = |model: &str| SessionSpec::new("/work", "hello").with_model(Some(model.into()));

    let turn = play_with(
        &AcpDriver::gemini(),
        "models",
        &asking("gemini-2.5-pro"),
        "",
    );
    assert!(prompted(&turn));
    assert_eq!(turn.sent.last().unwrap()["method"], "session/prompt");

    // Copilot offers a model this account cannot use, and says so when asked.
    let turn = play_with(&AcpDriver::copilot(), "models", &asking("auto"), "");
    assert!(!prompted(&turn));
    let (state, summary) = ending(&turn);
    assert_eq!(state, SessionState::Failed);
    assert!(
        summary
            .unwrap()
            .contains("Auto is unavailable for this account")
    );

    // Gemini takes any name without a word, so it is checked here.
    let turn = play_with(&AcpDriver::gemini(), "models", &asking("gemini-9"), "");
    assert!(!prompted(&turn));
    assert_eq!(
        ending(&turn),
        (
            SessionState::Failed,
            Some("Gemini does not offer the model gemini-9".into())
        )
    );

    // Unless the user added it, which makes it the agent's to judge.
    let added = asking("gemini-9").with_model_added(true);
    let turn = play_with(&AcpDriver::gemini(), "models", &added, "");
    let chosen = turn
        .sent
        .iter()
        .find(|line| line["method"] == "session/set_model")
        .unwrap();
    assert_eq!(chosen["params"]["modelId"], "gemini-9");
    assert!(prompted(&turn));
}

/// Ginka's own agent is the one whose every detail is known here, so it is
/// told the access mode, can be allowed a command for good, and is believed
/// about what it used.
#[test]
fn the_built_in_agent_is_driven_as_one_of_ours() {
    let driver = AcpDriver::built_in().with_program("ginka-agent");
    let spec = SessionSpec::new("/work", "Make a file").with_access_mode(AccessMode::ReadOnly);
    assert_eq!(
        driver.start_command(&spec).args,
        ["acp", "--access", "read-only"]
    );
    assert_eq!(driver.home_variable(), Some("GINKA_AGENT_HOME"));
    assert_eq!(driver.parse_auth("Not signed in\n"), Some((false, None)));
    assert!(matches!(
        driver.parse_auth("Signed in with an API key\n"),
        Some((true, Some(_)))
    ));
    assert_eq!(driver.parse_auth("something else"), None);

    let mut state = ParseState::default();
    driver.begin(&spec, None, &mut state);
    let mut events = Vec::new();
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s","configOptions":[{"id":"model","category":"model","type":"select","currentValue":"gpt-5.5","options":[{"value":"gpt-5.5","name":"gpt-5.5"}]}]}}"#,
        r#"{"jsonrpc":"2.0","id":0,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c1","title":"cargo test","kind":"execute","rawInput":{"command":"cargo test"}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"reject","name":"Reject","kind":"reject_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c2","title":"Write a.txt","kind":"edit"},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c3","title":"ginka_push","kind":"other","_meta":{"ginka":{"server":"ginka","tool":"ginka_push"}}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c4","title":"ginka_session_respond","kind":"other","_meta":{"ginka":{"server":"ginka","tool":"ginka_session_respond"}}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c5","title":"other: ginka_push","kind":"other","_meta":{"ginka":{"server":"other","tool":"ginka_push"}}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"session/request_permission","params":{"sessionId":"s","toolCall":{"toolCallId":"c6","title":"ginka_push","kind":"other","_meta":{"ginka":{"server":"ginka","tool":"ginka_push","host":"gaming-pc"}}},"options":[{"optionId":"allow","name":"Allow","kind":"allow_once"}]}}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn","usage":{"inputTokens":300,"outputTokens":30,"cachedReadTokens":120,"thoughtTokens":12}}}"#,
    ] {
        events.extend(driver.parse_line(line, &mut state));
    }
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Connected { model: Some(model), .. } if model == "gpt-5.5"
    )));
    let asked: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::AskUser { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let standing = driver.standing_request(asked[0]).unwrap();
    assert_eq!(standing.text, "cargo test");
    assert!(
        driver
            .encode_response(asked[0], ginka_core::driver::ALLOW)
            .unwrap()
            .contains(r#""optionId":"allow""#)
    );
    assert_eq!(driver.standing_request(asked[1]), None, "not a file");
    assert_eq!(
        driver.standing_request(asked[2]).unwrap().text,
        "ginka_push"
    );
    assert_eq!(
        driver.standing_request(asked[3]),
        None,
        "it answers for others"
    );
    assert_eq!(driver.standing_request(asked[4]), None, "another server's");
    assert_eq!(
        driver.standing_request(asked[5]).unwrap().text,
        "ginka_push on gaming-pc",
        "another machine is allowed apart from this one"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::Usage { usage } if usage.input_tokens == 300 && usage.reasoning_tokens == 12
    )));
}

/// The built-in agent is handed the attachments a prompt mentions, and only
/// those; every other agent is sent the words alone, as before.
#[test]
fn attachments_are_handed_to_the_built_in_agent() {
    let directory = tempfile::tempdir().unwrap();
    let store = ginka_core::attachment::AttachmentStore::new(directory.path().join("attach ments"));
    let shot = store.put("shot.png", b"png").unwrap();
    store.put("another.png", b"png").unwrap();
    let text = ginka_core::attachment::expand_references(
        &format!("Like {0}. Again: {0}", shot.reference),
        &store,
    );
    let spec = SessionSpec::new("/work", &text).with_attachments(store.root());
    let sent = |driver: &AcpDriver| {
        let mut state = ParseState::default();
        driver.begin(&spec, None, &mut state);
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}"#,
        ] {
            driver.parse_line(line, &mut state);
        }
        let prompt = state
            .outbox
            .iter()
            .find(|line| line.contains("session/prompt"))
            .expect("a prompt");
        serde_json::from_str::<serde_json::Value>(prompt).unwrap()["params"]["prompt"].clone()
    };
    let blocks = sent(&AcpDriver::built_in());
    assert_eq!(blocks[0]["text"], text);
    assert_eq!(blocks[1]["type"], "resource_link");
    let uri = url::Url::parse(blocks[1]["uri"].as_str().unwrap()).unwrap();
    assert_eq!(uri.to_file_path().unwrap(), shot.path);
    assert_eq!(blocks.as_array().unwrap().len(), 2, "{blocks}");
    assert_eq!(
        sent(&AcpDriver::opencode()).as_array().unwrap().len(),
        1,
        "its own tools open the path"
    );
}
