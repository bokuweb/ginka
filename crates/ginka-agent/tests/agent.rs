//! Whole turns: a client on one side, a stand-in for OpenAI's server on the
//! other, and a real worktree between them.

use ginka_agent::acp::{Setup, serve};
use ginka_agent::key::{Key, KeyStore};
use ginka_agent::tools::{Access, Running};
use serde_json::{Value, json};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

/// What the server answers a request with.
enum Reply {
    /// Output items, as one finished answer.
    Items(Vec<Value>),
    /// A status and a JSON body.
    Status(u16, Value),
    /// Half an answer, and then the connection is gone.
    CutOff,
    /// Nothing, for as long as the test takes.
    Silence,
}

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Value>>>,
}

fn said(text: &str) -> Value {
    json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]})
}

fn thought(id: &str) -> Value {
    json!({"type": "reasoning", "id": id, "summary": [], "encrypted_content": format!("sealed-{id}")})
}

fn call(id: &str, name: &str, arguments: Value) -> Value {
    json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments.to_string()})
}

impl Server {
    fn start(models: Reply, replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut length, mut key) = (String::new(), 0, String::new());
                reader.read_line(&mut first).unwrap();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim().split_once(": ") else {
                        break;
                    };
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.parse().unwrap(),
                        "authorization" => key = value.to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                assert_eq!(key, "Bearer sk-test");
                let listing = first.starts_with("GET /v1/models ");
                let reply = if listing {
                    &models
                } else {
                    assert!(first.starts_with("POST /v1/responses "), "{first}");
                    requests
                        .lock()
                        .unwrap()
                        .push(serde_json::from_slice(&body).unwrap());
                    &replies.next().expect("no more answers")
                };
                let (status, kind, body) = match reply {
                    Reply::Status(status, body) => (*status, "application/json", body.to_string()),
                    Reply::Items(items) => (200, "text/event-stream", events(items)),
                    Reply::CutOff => {
                        let delta = json!({"type": "response.output_text.delta", "delta": "Half"});
                        (200, "text/event-stream", format!("data: {delta}\n\n"))
                    }
                    Reply::Silence => {
                        held.push(stream);
                        continue;
                    }
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self { base, seen }
    }

    fn seen(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

fn events(items: &[Value]) -> String {
    let mut text = String::new();
    let mut event = |value: Value| text.push_str(&format!("event: x\ndata: {value}\n\n"));
    for item in items {
        if let Some(said) = item.pointer("/content/0/text").and_then(Value::as_str) {
            for word in said.split_inclusive(' ') {
                event(json!({"type": "response.output_text.delta", "delta": word}));
            }
        }
        event(json!({"type": "response.output_item.done", "item": item}));
    }
    event(json!({"type": "response.completed", "response": {"usage": {
        "input_tokens": 100, "output_tokens": 10, "total_tokens": 110,
        "input_tokens_details": {"cached_tokens": 40},
        "output_tokens_details": {"reasoning_tokens": 4},
    }}}));
    text
}

fn models() -> Reply {
    Reply::Status(
        200,
        json!({"data": [{"id": "gpt-5"}, {"id": "gpt-5.2"}, {"id": "gpt-4.1"}, {"id": "gpt-5-pro"}]}),
    )
}

/// A client, the way Ginka's daemon is one.
struct Client {
    input: tokio::io::DuplexStream,
    output: mpsc::UnboundedReceiver<String>,
    served: tokio::task::JoinHandle<std::io::Result<()>>,
    next: u64,
    /// Everything the agent said that was not an answer.
    updates: Vec<Value>,
    /// What to say to a permission request, and the requests there were.
    allow: bool,
    asked: Vec<Value>,
}

struct Place {
    _directory: tempfile::TempDir,
    home: PathBuf,
    worktree: PathBuf,
}

impl Place {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let worktree = directory.path().join("worktree");
        std::fs::create_dir(&worktree).unwrap();
        let made = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&worktree)
            .status();
        assert!(made.unwrap().success());
        std::fs::write(worktree.join("notes.txt"), "one\ntwo\n").unwrap();
        Self {
            home: directory.path().join("home"),
            worktree,
            _directory: directory,
        }
    }

    fn keys(&self) -> KeyStore {
        KeyStore::File(self.home.join("key"))
    }

    fn client(&self, server: &Server, access: Access) -> Client {
        self.keys().save(&Key::new("sk-test").unwrap()).unwrap();
        self.client_without_key(server, access)
    }

    fn client_without_key(&self, server: &Server, access: Access) -> Client {
        let (input, theirs) = tokio::io::duplex(1 << 20);
        let (sender, output) = mpsc::unbounded_channel();
        let setup = Setup {
            home: self.home.clone(),
            keys: self.keys(),
            base: Some(server.base.clone()),
            access,
        };
        let served = tokio::spawn(serve(
            setup,
            tokio::io::BufReader::new(theirs),
            sender,
            Running::default(),
        ));
        Client {
            input,
            output,
            served,
            next: 0,
            updates: Vec::new(),
            allow: true,
            asked: Vec::new(),
        }
    }
}

impl Client {
    async fn write(&mut self, message: Value) {
        self.input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn ask(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(30), self.output.recv())
            .await
            .expect("the agent said nothing")
            .expect("the agent is gone");
        serde_json::from_str(&line).unwrap()
    }

    /// Read on to the answer to `id`, answering what is asked on the way.
    async fn answer(&mut self, id: u64) -> Value {
        loop {
            let message = self.read().await;
            if message["method"] == "session/request_permission" {
                let option = if self.allow { "allow" } else { "reject" };
                self.write(json!({"jsonrpc": "2.0", "id": message["id"], "result":
                    {"outcome": {"outcome": "selected", "optionId": option}}}))
                    .await;
                self.asked.push(message["params"].clone());
            } else if message["method"] == "session/update" {
                self.updates.push(message["params"]["update"].clone());
            } else if message["id"] == id {
                return message;
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.ask(method, params).await;
        self.answer(id).await
    }

    async fn open(&mut self, worktree: &Path) -> String {
        let opened = self
            .call("session/new", json!({"cwd": worktree, "mcpServers": []}))
            .await;
        opened["result"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("{opened}"))
            .to_string()
    }

    async fn prompt(&mut self, session: &str, text: &str) -> Value {
        self.call(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        )
        .await
    }

    fn said(&self) -> String {
        self.updates
            .iter()
            .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|update| update["content"]["text"].as_str())
            .collect()
    }

    /// How each call ended, by its id.
    fn ended(&self, id: &str) -> (&str, &str) {
        let update = self
            .updates
            .iter()
            .find(|update| {
                update["sessionUpdate"] == "tool_call_update" && update["toolCallId"] == id
            })
            .unwrap_or_else(|| panic!("{id} never ended: {:#?}", self.updates));
        (
            update["status"].as_str().unwrap(),
            update["content"][0]["content"]["text"].as_str().unwrap(),
        )
    }
}

/// What the model was given as the result of `id`.
fn result_of<'a>(request: &'a Value, id: &str) -> &'a str {
    request["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == id)
        .and_then(|item| item["output"].as_str())
        .unwrap_or_else(|| panic!("no result of {id} in {request:#}"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_reads_edits_runs_and_answers() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![
                thought("rs_1"),
                call("c1", "read_file", json!({"path": "notes.txt"})),
            ]),
            Reply::Items(vec![
                said("Changing it. "),
                call(
                    "c2",
                    "edit_file",
                    json!({"path": "notes.txt", "old": "two", "new": "three"}),
                ),
                call(
                    "c3",
                    "run_command",
                    json!({"command": "cat notes.txt; exit 3"}),
                ),
            ]),
            Reply::Items(vec![said("It says three.")]),
        ],
    );
    let place = Place::new();
    std::fs::write(place.worktree.join("AGENTS.md"), "Speak plainly.").unwrap();
    let mut client = place.client(&server, Access::Ask);
    let hello = client
        .call("initialize", json!({"protocolVersion": 1}))
        .await;
    assert_eq!(hello["result"]["agentCapabilities"]["loadSession"], true);
    let session = client.open(&place.worktree).await;
    let ended = client.prompt(&session, "Say three").await;

    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(ended["result"]["usage"]["inputTokens"], 300);
    assert_eq!(ended["result"]["usage"]["cachedReadTokens"], 120);
    assert_eq!(client.said(), "Changing it. It says three.");
    assert_eq!(
        std::fs::read_to_string(place.worktree.join("notes.txt")).unwrap(),
        "one\nthree\n"
    );
    assert_eq!(client.ended("c1"), ("completed", "1\tone\n2\ttwo\n"));
    assert_eq!(client.ended("c2"), ("completed", "Done."));
    assert_eq!(
        client.ended("c3"),
        ("failed", "one\nthree\n(exit code 3)"),
        "one that came back with an error is shown as failed"
    );
    // In this mode only the command is asked about, by its exact words.
    assert_eq!(client.asked.len(), 1);
    assert_eq!(
        client.asked[0]["toolCall"]["rawInput"]["command"],
        "cat notes.txt; exit 3"
    );

    let seen = server.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0]["model"], "gpt-5.2", "the newest plain one");
    assert_eq!(seen[0]["reasoning"]["effort"], "medium");
    assert_eq!(seen[0]["store"], false);
    let system = seen[0]["instructions"].as_str().unwrap();
    assert!(system.contains("Speak plainly."), "{system}");
    let offered: Vec<&str> = seen[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(offered.contains(&"run_command") && !offered.contains(&"present_ui"));
    assert!(
        seen[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "reasoning" && item["encrypted_content"] == "sealed-rs_1"),
        "the model gets its own reasoning back"
    );
    assert_eq!(result_of(&seen[1], "c1"), "1\tone\n2\ttwo\n");
    for request in &seen {
        for item in request["input"].as_array().unwrap() {
            let id = item["call_id"].as_str().unwrap_or_default();
            assert!(id.len() <= 64, "{id}");
        }
    }
    drop(client.input);
    client.served.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_command_does_not_run_and_the_model_is_told() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call(
                "c1",
                "run_command",
                json!({"command": "touch made"}),
            )]),
            Reply::Items(vec![said("Not done.")]),
            Reply::Items(vec![call(
                "c2",
                "write_file",
                json!({"path": "new/file.txt", "contents": "x"}),
            )]),
            Reply::Items(vec![said("Neither.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::ReadOnly);
    client.allow = false;
    let session = client.open(&place.worktree).await;
    client.prompt(&session, "Make it").await;
    client.prompt(&session, "Then write it").await;

    assert_eq!(client.asked.len(), 2, "read-only asks about files too");
    assert!(!place.worktree.join("made").exists());
    assert!(!place.worktree.join("new").exists());
    let seen = server.seen();
    assert!(result_of(&seen[1], "c1").contains("did not allow"));
    assert!(result_of(&seen[3], "c2").contains("did not allow"));
    assert_eq!(
        seen[3]["input"][0]["content"], "Make it",
        "one conversation"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_asks_about_nothing() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call(
                "c1",
                "run_command",
                json!({"command": "echo made > made"}),
            )]),
            Reply::Items(vec![said("Made.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    client.prompt(&session, "Make it").await;
    assert!(client.asked.is_empty());
    assert!(place.worktree.join("made").exists());
    assert_eq!(
        client.ended("c1"),
        ("completed", "(exit code 0, no output)")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_file_tools_stay_in_the_worktree_and_out_of_git() {
    let calls = [
        ("a", "read_file", json!({"path": "../secret"})),
        ("b", "read_file", json!({"path": "out/secret"})),
        (
            "c",
            "write_file",
            json!({"path": "nowhere", "contents": "x"}),
        ),
        (
            "d",
            "write_file",
            json!({"path": ".GIT/hooks/pre-commit", "contents": "x"}),
        ),
        (
            "e",
            "write_file",
            json!({"path": "out/new", "contents": "x"}),
        ),
        (
            "f",
            "edit_file",
            json!({"path": "notes.txt", "old": "nine", "new": "x"}),
        ),
        (
            "g",
            "edit_file",
            json!({"path": "notes.txt", "old": "o", "new": "x"}),
        ),
        ("h", "list_files", json!({"path": "/etc"})),
    ];
    let server = Server::start(
        models(),
        vec![
            Reply::Items(
                calls
                    .iter()
                    .map(|(id, name, arguments)| call(id, name, arguments.clone()))
                    .collect(),
            ),
            Reply::Items(vec![said("None of it.")]),
        ],
    );
    let place = Place::new();
    let outside = place.worktree.parent().unwrap().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret"), "secret").unwrap();
    std::fs::write(place.worktree.parent().unwrap().join("secret"), "secret").unwrap();
    std::os::unix::fs::symlink(&outside, place.worktree.join("out")).unwrap();
    std::os::unix::fs::symlink(outside.join("made"), place.worktree.join("nowhere")).unwrap();

    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    let ended = client.prompt(&session, "Try").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    for (id, expected) in [
        ("a", "outside the worktree"),
        ("b", "outside the worktree"),
        ("c", "leads nowhere"),
        ("d", "git's own files"),
        ("e", "outside the worktree"),
        ("f", "not in notes.txt"),
        ("g", "2 times"),
        ("h", "outside the worktree"),
    ] {
        let (status, text) = client.ended(id);
        assert_eq!(status, "failed", "{id}");
        assert!(text.contains(expected), "{id}: {text}");
        assert!(result_of(&server.seen()[1], id).contains(expected));
    }
    assert!(!outside.join("made").exists() && !outside.join("new").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn looking_around_leaves_out_what_git_ignores() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![
                call("a", "list_files", json!({})),
                call("b", "list_files", json!({"glob": "*.rs"})),
                call("c", "search", json!({"pattern": "fn (one|two)"})),
                call(
                    "d",
                    "search",
                    json!({"pattern": "(", "literal": true, "path": "src"}),
                ),
                call("e", "search", json!({"pattern": "nothing like it"})),
                call("f", "search", json!({"pattern": "("})),
                call(
                    "g",
                    "read_file",
                    json!({"path": "notes.txt", "first_line": 2}),
                ),
                call("h", "read_file", json!({"path": "notes.txt", "lines": 1})),
            ]),
            Reply::Items(vec![said("Looked.")]),
        ],
    );
    let place = Place::new();
    for (path, text) in [
        (".gitignore", "built/\n"),
        ("src/日本 語.rs", "fn one() {}\n"),
        ("built/two.rs", "fn two() {}\n"),
    ] {
        let path = place.worktree.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut client = place.client(&server, Access::ReadOnly);
    let session = client.open(&place.worktree).await;
    client.prompt(&session, "Look").await;
    assert!(client.asked.is_empty());
    assert_eq!(
        client.ended("a").1,
        ".gitignore\nnotes.txt\nsrc/日本 語.rs\n"
    );
    assert_eq!(client.ended("b").1, "src/日本 語.rs\n");
    assert_eq!(client.ended("c").1, "src/日本 語.rs:1: fn one() {}\n");
    assert_eq!(client.ended("d").1, "src/日本 語.rs:1: fn one() {}\n");
    assert_eq!(client.ended("e"), ("completed", "No matches."));
    assert_eq!(client.ended("f").0, "failed");
    assert_eq!(client.ended("g").1, "2\ttwo\n");
    assert_eq!(client.ended("h").1, "1\tone\n(1 of 2 lines shown)\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_process_goes_on_with_the_conversation() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![thought("rs_1"), said("Hello.")]),
            Reply::Items(vec![said("Again.")]),
            Reply::Items(vec![said("And again.")]),
        ],
    );
    let place = Place::new();
    let mut first = place.client(&server, Access::Ask);
    let session = first.open(&place.worktree).await;
    first.prompt(&session, "One").await;
    drop(first.input);
    first.served.await.unwrap().unwrap();

    let mut second = place.client(&server, Access::Ask);
    let loaded = second
        .call(
            "session/load",
            json!({"sessionId": session, "cwd": place.worktree, "mcpServers": []}),
        )
        .await;
    assert_eq!(
        loaded["result"]["configOptions"][0]["currentValue"],
        "gpt-5.2"
    );
    assert_eq!(second.updates[0]["sessionUpdate"], "user_message_chunk");
    assert_eq!(second.said(), "Hello.");
    let ended = second.prompt(&session, "Two").await;
    assert_eq!(
        ended["result"]["usage"]["inputTokens"], 200,
        "counted over the whole conversation"
    );
    // Another model cannot read this one's reasoning.
    for (option, value) in [
        ("model", "gpt-4.1"),
        ("model", "gpt-9-new"),
        ("effort", "high"),
    ] {
        let set = second
            .call(
                "session/set_config_option",
                json!({"sessionId": session, "configId": option, "value": value}),
            )
            .await;
        let offered = set["result"]["configOptions"].as_array().unwrap();
        assert_eq!(
            offered.len(),
            if value == "gpt-4.1" { 1 } else { 2 },
            "{set}"
        );
    }
    second.prompt(&session, "Three").await;

    let seen = server.seen();
    let sealed = |request: &Value| request.to_string().contains("sealed-rs_1");
    assert!(sealed(&seen[1]) && !sealed(&seen[2]));
    assert_eq!(seen[2]["model"], "gpt-9-new");
    assert_eq!(seen[2]["reasoning"]["effort"], "high");
    let said: Vec<&str> = seen[2]["input"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["content"].as_str())
        // The engine's own note of where things stand, at the end of each.
        .filter(|text| !text.starts_with("Harness state"))
        .collect();
    assert_eq!(said, ["One", "Hello.", "Two", "Again.", "Three"]);

    let gone = second
        .call("session/delete", json!({"sessionId": session}))
        .await;
    assert!(gone["result"].is_object());
    let loaded = second
        .call(
            "session/load",
            json!({"sessionId": session, "cwd": place.worktree}),
        )
        .await;
    assert!(loaded["error"].is_object());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_stops_the_command_and_what_it_started() {
    let server = Server::start(
        models(),
        vec![Reply::Items(vec![call(
            "c1",
            "run_command",
            json!({"command": "echo on; (sleep 2; touch late) & wait"}),
        )])],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    let prompt = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Go"}]}),
        )
        .await;
    while client.read().await["params"]["update"]["sessionUpdate"] != "tool_call" {}
    tokio::time::sleep(Duration::from_millis(300)).await;
    client
        .write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let ended = client.answer(prompt).await;
    assert_eq!(ended["result"]["stopReason"], "cancelled", "{ended}");
    assert!(client.ended("c1").1.contains("the turn was cancelled"));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!place.worktree.join("late").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_does_not_wait_for_the_model_or_for_an_answer() {
    let server = Server::start(
        models(),
        vec![
            Reply::Silence,
            Reply::Items(vec![call(
                "c1",
                "run_command",
                json!({"command": "touch made"}),
            )]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    for wait_for in ["", "session/request_permission"] {
        let prompt = client
            .ask(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": "Go"}]}),
            )
            .await;
        if wait_for.is_empty() {
            // Cancelled sooner, and the model's silence is left for the next.
            while server.seen().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } else {
            while client.read().await["method"] != wait_for {}
        }
        client
            .write(json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}))
            .await;
        let ended = client.answer(prompt).await;
        assert_eq!(ended["result"]["stopReason"], "cancelled", "{ended}");
    }
    assert!(!place.worktree.join("made").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_takes_too_long_is_stopped() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call(
                "c1",
                "run_command",
                json!({"command": "echo on; sleep 60", "seconds": 1}),
            )]),
            // One left in the background does not keep the turn.
            Reply::Items(vec![call(
                "c2",
                "run_command",
                json!({"command": "sleep 20 & echo started"}),
            )]),
            Reply::Items(vec![said("Done.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    let started = std::time::Instant::now();
    client.prompt(&session, "Go").await;
    assert!(started.elapsed() < Duration::from_secs(15));
    assert_eq!(
        client.ended("c1"),
        ("failed", "on\n(stopped after 1 seconds)")
    );
    assert_eq!(client.ended("c2"), ("completed", "started\n(exit code 0)"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_answer_is_asked_for_again() {
    let busy = json!({"error": {"message": "try later", "code": "server_error"}});
    let server = Server::start(
        models(),
        vec![
            Reply::Status(503, busy),
            Reply::CutOff,
            Reply::Items(vec![said("Whole.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    let ended = client.prompt(&session, "Go").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert!(client.said().ends_with("Whole."));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_refuses_is_said_and_the_conversation_survives() {
    let broke = json!({"error": {"message": "You exceeded your current quota", "code": "insufficient_quota"}});
    let server = Server::start(
        models(),
        vec![Reply::Status(429, broke), Reply::Items(vec![said("Back.")])],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    let ended = client.prompt(&session, "Go").await;
    assert_eq!(
        ended["error"]["message"], "You exceeded your current quota",
        "{ended}"
    );
    let ended = client.prompt(&session, "Go on").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_key_that_works_the_client_is_told_to_sign_in() {
    let refused = json!({"error": {"message": "Incorrect API key provided: sk-t**st"}});
    let server = Server::start(Reply::Status(401, refused), Vec::new());
    let place = Place::new();
    let opening = json!({"cwd": place.worktree, "mcpServers": []});
    let mut client = place.client_without_key(&server, Access::Ask);
    let answer = client.call("session/new", opening.clone()).await;
    assert_eq!(answer["error"]["code"], -32000);
    let mut client = place.client(&server, Access::Ask);
    let answer = client.call("session/new", opening).await;
    assert_eq!(answer["error"]["code"], -32000);
    assert_eq!(answer["error"]["message"], "the API key was refused");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_may_not_list_models_still_works() {
    let server = Server::start(
        Reply::Status(403, json!({})),
        vec![Reply::Items(vec![said("Hello.")])],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    let ended = client.prompt(&session, "Hi").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(server.seen()[0]["model"], "gpt-5");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_is_shown_as_it_changes() {
    let plan = |status: &str| json!({"goal": "Do it", "steps": [{"description": "First", "status": status}]});
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "update_task_state", plan("in_progress"))]),
            Reply::Items(vec![call("c2", "update_task_state", plan("completed"))]),
            Reply::Items(vec![said("Done.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    client.prompt(&session, "Go").await;
    let shown: Vec<&str> = client
        .updates
        .iter()
        .filter(|update| update["sessionUpdate"] == "plan")
        .filter_map(|update| update["entries"][0]["status"].as_str())
        .collect();
    assert_eq!(shown, ["in_progress", "completed"]);
}

/// A stand-in MCP server: one tool that says it only reads, one that does
/// not, one that never answers, and one that ends the server. It writes down
/// what it hears.
const MCP_SERVER: &str = r#"
while read -r line; do
  printf '%s\n' "$line" >> "$HEARD"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  answer() { printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$1"; }
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":"p","method":"ping"}\n'
      answer '{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"instructions":"Mind the gap."}' ;;
    *'"cursor":"more"'*)
      answer '{"tools":[{"name":"hang","inputSchema":{"type":"object"}},{"name":"quit","inputSchema":{"type":"object"}},{"name":"broken","inputSchema":{"type":"object","required":"x"}}]}' ;;
    *'"method":"tools/list"'*)
      answer '{"nextCursor":"more","tools":[{"name":"look","description":"Look.","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":true}},{"name":"do","inputSchema":{"type":"object","properties":{"what":{"type":"string"}},"required":["what"]}}]}' ;;
    *'"name":"look"'*) answer '{"content":[{"type":"text","text":"a gap"}]}' ;;
    *'"name":"do"'*) answer '{"content":[{"type":"text","text":"did it"}],"isError":false}' ;;
    *'"name":"quit"'*) exit 0 ;;
  esac
done
"#;

impl Place {
    fn heard(&self) -> String {
        std::fs::read_to_string(self.home.join("heard")).unwrap_or_default()
    }

    fn mcp_server(&self, name: &str) -> Value {
        json!({"name": name, "command": "sh", "args": ["-c", MCP_SERVER],
            "env": [{"name": "HEARD", "value": self.home.join("heard")}]})
    }
}

impl Client {
    async fn open_with(&mut self, worktree: &Path, servers: Value) -> String {
        let opened = self
            .call(
                "session/new",
                json!({"cwd": worktree, "mcpServers": servers}),
            )
            .await;
        opened["result"]["sessionId"].as_str().unwrap().to_string()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_clients_mcp_servers_are_used_and_asked_about() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "mcp__gap__look", json!({}))]),
            Reply::Items(vec![call("c2", "mcp__gap__do", json!({"what": "jump"}))]),
            Reply::Items(vec![said("Done.")]),
            Reply::Items(vec![call("c3", "mcp__gap__do", json!({"what": "jump"}))]),
            Reply::Items(vec![said("Not done.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let servers = json!([
        place.mcp_server("gap"),
        {"name": "missing", "command": "/nowhere/at-all", "args": [], "env": []},
    ]);
    let session = client.open_with(&place.worktree, servers).await;
    assert_eq!(place.heard(), "", "nothing starts before a prompt");

    let ended = client.prompt(&session, "Look, then jump").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(client.ended("c1"), ("completed", "a gap"));
    assert_eq!(client.ended("c2"), ("completed", "did it"));
    assert_eq!(client.asked.len(), 1, "{:#?}", client.asked);
    let asked = &client.asked[0]["toolCall"];
    assert_eq!(asked["title"], "gap: do");
    assert_eq!(
        asked["_meta"]["ginka"],
        json!({"server": "gap", "tool": "do"})
    );
    assert!(
        asked["content"].to_string().contains("jump"),
        "what it is called with is shown: {asked}"
    );
    let missing = client
        .updates
        .iter()
        .find(|update| update["title"] == "Start the MCP server missing")
        .expect("a server that does not start is said");
    let missing = missing["toolCallId"].as_str().unwrap();
    assert_eq!(client.ended(missing).0, "failed");

    let request = &server.seen()[0];
    let names: Vec<&str> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .filter(|name| name.starts_with("mcp__"))
        .collect();
    assert_eq!(
        names,
        [
            "mcp__gap__do",
            "mcp__gap__hang",
            "mcp__gap__look",
            "mcp__gap__quit"
        ],
        "every page, and a tool that cannot be used is left out alone"
    );
    assert!(
        request["instructions"]
            .to_string()
            .contains("Mind the gap.")
    );
    assert_eq!(result_of(&server.seen()[2], "c2"), "did it");

    // Refused, it is not called; and the server is the one that was started.
    client.allow = false;
    client.prompt(&session, "Again").await;
    assert_eq!(client.ended("c3"), ("failed", "Not allowed."));
    let heard = place.heard();
    assert_eq!(heard.matches(r#""name":"do""#).count(), 1);
    assert_eq!(heard.matches(r#""method":"initialize""#).count(), 1);
    assert!(heard.contains(r#""id":"p""#), "a ping is answered");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_mcp_server_that_hangs_or_ends_does_not_take_the_turn_with_it() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "mcp__gap__quit", json!({}))]),
            Reply::Items(vec![said("It went away.")]),
            Reply::Items(vec![call("c2", "mcp__gap__hang", json!({}))]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client
        .open_with(&place.worktree, json!([place.mcp_server("gap")]))
        .await;
    let ended = client.prompt(&session, "Quit").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(
        client.ended("c1"),
        ("failed", "the MCP server gap has stopped")
    );
    assert!(client.asked.is_empty());

    // It is started again for the next prompt.
    let id = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Hang"}]}),
        )
        .await;
    while !place.heard().contains(r#""name":"hang""#) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    client
        .write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let ended = client.answer(id).await;
    assert_eq!(ended["result"]["stopReason"], "cancelled", "{ended}");
    for _ in 0..100 {
        if place.heard().contains("notifications/cancelled") {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the server was not told: {}", place.heard());
}

/// What an MCP server over HTTP was sent: the method, the message, and the
/// headers that matter.
#[derive(Clone, Debug)]
struct Posted {
    method: String,
    message: Value,
    key: String,
    session: String,
    version: String,
}

/// A stand-in MCP server over streamable HTTP, which wants a key. It answers
/// as JSON and as events, asks for a ping in the middle of one, forgets its
/// session, redirects, and keeps a caller waiting.
struct Far {
    url: String,
    posted: Arc<Mutex<Vec<Posted>>>,
}

impl Far {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let posted = Arc::new(Mutex::new(Vec::new()));
        let heard = posted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, heard) = (stream.unwrap(), heard.clone());
                std::thread::spawn(move || Self::answer(stream, &heard));
            }
        });
        Self { url, posted }
    }

    fn answer(mut stream: std::net::TcpStream, heard: &Mutex<Vec<Posted>>) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        let mut headers = std::collections::HashMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let Some((name, value)) = line.trim().split_once(':') else {
                break;
            };
            headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
        }
        let header = |name: &str| headers.get(name).cloned().unwrap_or_default();
        let mut body = vec![0; header("content-length").parse().unwrap_or(0)];
        reader.read_exact(&mut body).unwrap();
        let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        heard.lock().unwrap().push(Posted {
            method: first.split(' ').next().unwrap().to_string(),
            message: message.clone(),
            key: header("authorization"),
            session: header("mcp-session-id"),
            version: header("mcp-protocol-version"),
        });
        let mut reply = |status: &str, more: &str, body: &str| {
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\n{more}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        };
        if first.contains(" /moved ") {
            return reply("308 X", "location: /mcp?key=s3cret\r\n", "");
        }
        if header("authorization") != "Bearer far-key" {
            return reply("401 X", "", "");
        }
        let (id, name) = (&message["id"], message["params"]["name"].as_str());
        let result = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
        let text = |text: &str| result(json!({"content": [{"type": "text", "text": text}]}));
        let event = |message: Value| format!("event: message\ndata: {message}\n\n");
        let (events, json) = (
            "content-type: text/event-stream\r\n",
            "content-type: application/json\r\n",
        );
        match (message["method"].as_str(), name) {
            (Some("initialize"), _) => {
                let hello = result(json!({"protocolVersion": "2025-03-26",
                    "capabilities": {"tools": {}}, "instructions": "Mind the distance."}));
                let more = format!("{events}Mcp-Session-Id: s-1\r\n");
                reply("200 OK", &more, &event(hello));
            }
            (Some("tools/list"), _) => {
                let tool = |name: &str| {
                    json!({"name": name, "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": name != "do"}})
                };
                let tools = ["look", "do", "hang", "forget", "broken"].map(tool);
                reply("200 OK", json, &result(json!({"tools": tools})).to_string());
            }
            (_, Some("look")) => {
                let ping = json!({"jsonrpc": "2.0", "id": "p", "method": "ping"});
                reply("200 OK", events, &(event(ping) + &event(text("far off"))));
            }
            (_, Some("do")) => reply("200 OK", json, &text("did it there").to_string()),
            (_, Some("broken")) => reply("200 OK", events, ": nothing\n\n"),
            (_, Some("forget")) => reply("404 X", "", ""),
            (_, Some("hang")) => std::thread::sleep(Duration::from_secs(60)),
            _ => reply("202 X", "", ""),
        }
    }

    fn described(&self, name: &str, key: &str) -> Value {
        json!({"type": "http", "name": name, "url": self.url,
            "headers": [{"name": "Authorization", "value": format!("Bearer {key}")}]})
    }

    fn posted(&self, method: &str) -> Vec<Posted> {
        let posted = self.posted.lock().unwrap();
        let named = |posted: &&Posted| {
            posted.method == method || posted.message["method"].as_str() == Some(method)
        };
        posted.iter().filter(named).cloned().collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_over_http_is_used_like_any_other() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "mcp__far__look", json!({}))]),
            Reply::Items(vec![call("c2", "mcp__far__do", json!({}))]),
            Reply::Items(vec![call("c3", "mcp__far__broken", json!({}))]),
            Reply::Items(vec![call("c4", "mcp__near__look", json!({}))]),
            Reply::Items(vec![said("Done.")]),
        ],
    );
    let (place, far) = (Place::new(), Far::start());
    let mut client = place.client(&server, Access::Ask);
    let mut moved = far.described("moved", "far-key");
    moved["url"] = json!(far.url.replace("/mcp", "/moved"));
    let servers = json!([
        far.described("far", "far-key"),
        place.mcp_server("near"),
        far.described("locked", "another-key"),
        moved,
        {"type": "http", "name": "gone", "url": "http://127.0.0.1:1/mcp", "headers": []},
        {"type": "sse", "name": "old", "url": far.url, "headers": []},
    ]);
    let session = client.open_with(&place.worktree, servers).await;
    assert!(far.posted("POST").is_empty(), "nothing before a prompt");

    let ended = client.prompt(&session, "Look").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(client.ended("c1"), ("completed", "far off"));
    assert_eq!(client.ended("c2"), ("completed", "did it there"));
    assert_eq!(
        client.ended("c3"),
        ("failed", "it ended the exchange without an answer")
    );
    assert_eq!(client.ended("c4"), ("completed", "a gap"));
    assert_eq!(
        client.asked.len(),
        1,
        "only about the one that changes things"
    );
    let instructions = server.seen()[0]["instructions"].to_string();
    assert!(instructions.contains("Mind the distance."));

    let mut failed: Vec<(String, String)> = client
        .updates
        .iter()
        .filter_map(|update| {
            let title = update["title"]
                .as_str()?
                .strip_prefix("Connect to the MCP server ")?;
            let id = update["toolCallId"].as_str()?;
            Some((title.to_string(), client.ended(id).1.to_string()))
        })
        .collect();
    failed.sort();
    let names: Vec<&str> = failed.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["gone", "locked", "moved"]);
    assert!(failed[0].1.contains("could not be reached"), "{failed:?}");
    assert!(failed[1].1.contains("refused the key"), "{failed:?}");
    assert!(failed[2].1.contains("has moved to http://"), "{failed:?}");
    assert!(!failed[2].1.contains("s3cret"), "{failed:?}");

    // The ready comes before the first question, in the session and the
    // version that were agreed on.
    let posted = far.posted("POST");
    let ours: Vec<&Posted> = posted.iter().filter(|sent| sent.session == "s-1").collect();
    assert_eq!(ours[0].message["method"], "notifications/initialized");
    assert_eq!(ours[1].message["method"], "tools/list");
    assert!(ours.iter().all(|sent| sent.version == "2025-03-26"));
    assert!(ours.iter().all(|sent| sent.key == "Bearer far-key"));
    assert!(
        ours.iter().any(|sent| sent.message["id"] == "p"),
        "a ping is answered"
    );

    // Told that the session is over.
    drop(client.input);
    for _ in 0..200 {
        if let [left] = &far.posted("DELETE")[..] {
            assert_eq!(left.session, "s-1");
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no goodbye: {:#?}", far.posted("DELETE"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_is_told_of_a_call_that_is_dropped() {
    use ginka_agent::mcp::{Described, Server, Servers};
    let (place, far) = (Place::new(), Far::start());
    // Where the stand-in writes what it hears.
    std::fs::create_dir(&place.home).unwrap();
    let described = Described::all(&json!([
        far.described("far", "far-key"),
        place.mcp_server("near")
    ]));
    let mut started = Vec::new();
    for described in &described {
        let server = Server::start(described, &place.worktree, &Running::default()).await;
        started.push(Arc::new(server.unwrap_or_else(|reason| panic!("{reason}"))));
    }
    let servers = Servers::new(started, |_| true);
    for name in ["mcp__far__hang", "mcp__near__hang"] {
        let tool = servers.tool(name).unwrap();
        let never = tokio_util::sync::CancellationToken::new();
        let (arguments, soon) = (json!({}), Duration::from_millis(200));
        let call = servers.call(tool, &arguments, &never);
        assert!(tokio::time::timeout(soon, call).await.is_err());
    }
    for _ in 0..500 {
        let near = place.heard().contains("notifications/cancelled");
        if near && !far.posted("notifications/cancelled").is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("not told: {}", place.heard());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_over_http_that_forgets_or_hangs_does_not_take_the_turn_with_it() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "mcp__far__forget", json!({}))]),
            Reply::Items(vec![said("It forgot me.")]),
            Reply::Items(vec![call("c2", "mcp__far__hang", json!({}))]),
        ],
    );
    let (place, far) = (Place::new(), Far::start());
    let mut client = place.client(&server, Access::Auto);
    let servers = json!([far.described("far", "far-key")]);
    let session = client.open_with(&place.worktree, servers).await;
    let ended = client.prompt(&session, "Forget").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(
        client.ended("c1"),
        ("failed", "the MCP server far has stopped")
    );

    // A session of its own for the next prompt.
    let id = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Hang"}]}),
        )
        .await;
    let wait = async |what: &dyn Fn() -> bool| {
        for _ in 0..500 {
            if what() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    };
    let hanging = || {
        let calls = far.posted("tools/call");
        calls
            .iter()
            .any(|call| call.message["params"]["name"] == "hang")
    };
    assert!(wait(&hanging).await);
    assert_eq!(far.posted("initialize").len(), 2);
    client
        .write(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let ended = client.answer(id).await;
    assert_eq!(ended["result"]["stopReason"], "cancelled", "{ended}");
    assert!(
        wait(&|| !far.posted("notifications/cancelled").is_empty()).await,
        "the server is told"
    );
}

/// A red dot, as a PNG.
const DOT: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

fn dot() -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(DOT)
        .unwrap()
}

/// The parts of the request's messages and results that are not plain text,
/// with what is in them, in their order.
fn parts(request: &Value) -> Vec<String> {
    request["input"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|item| {
            [&item["content"], &item["output"]]
                .into_iter()
                .filter_map(Value::as_array)
                .flatten()
        })
        .map(|part| match part["type"].as_str().unwrap() {
            "input_image" => part["image_url"].as_str().unwrap().to_string(),
            "input_text" => part["text"].as_str().unwrap().to_string(),
            other => panic!("{other}"),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_reach_the_model_and_stay_in_the_conversation() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![said("A dot.")]),
            Reply::Items(vec![
                call("c1", "read_file", json!({"path": "shot.png"})),
                call("c2", "view_image", json!({"path": "shot.png"})),
                call("c3", "view_image", json!({"path": "notes.txt"})),
                call("c4", "view_image", json!({"path": "../beside.png"})),
            ]),
            Reply::Items(vec![said("The same dot.")]),
        ],
    );
    let place = Place::new();
    let beside = place.worktree.parent().unwrap().join("beside.png");
    let notes = place.worktree.parent().unwrap().join("given.txt");
    let drawing = place.worktree.parent().unwrap().join("drawn over.svg");
    std::fs::write(&beside, dot()).unwrap();
    std::fs::write(&notes, "given\n").unwrap();
    std::fs::write(
        &drawing,
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="9" height="9"><image href="data:image/png;base64,{DOT}" width="9" height="9"/></svg>"#
        ),
    )
    .unwrap();
    std::fs::write(place.worktree.join("shot.png"), dot()).unwrap();

    let mut client = place.client(&server, Access::Ask);
    let hello = client
        .call("initialize", json!({"protocolVersion": 1}))
        .await;
    assert_eq!(
        hello["result"]["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );
    let session = client.open(&place.worktree).await;
    let link = |path: &Path| {
        json!({"type": "resource_link", "name": "x",
            "uri": url::Url::from_file_path(path).unwrap().as_str()})
    };
    let prompt = json!([
        {"type": "text", "text": "What is this?"},
        {"type": "image", "mimeType": "image/png", "data": DOT},
        link(&drawing),
        link(&notes),
        {"type": "image", "mimeType": "image/png", "data": "aGVsbG8="},
    ]);
    let ended = client
        .call(
            "session/prompt",
            json!({"sessionId": session, "prompt": prompt}),
        )
        .await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");

    let url = format!("data:image/png;base64,{DOT}");
    let first = parts(&server.seen()[0]);
    assert!(first[0].starts_with("What is this?\n\n"), "{}", first[0]);
    assert!(first[0].contains("given.txt") && first[0].contains("drawn over.svg"));
    assert!(
        first[0].contains("(A picture cannot be shown: it is not"),
        "{}",
        first[0]
    );
    assert_eq!(first[1], url);
    assert!(first[2].starts_with("data:image/png;base64,"), "drawn");
    assert_ne!(first[2], url);
    assert_eq!(first.len(), 3);

    // Another process goes on with it, and has the same pictures.
    drop(client);
    let mut client = place.client(&server, Access::Ask);
    let loaded = client
        .call(
            "session/load",
            json!({"sessionId": session, "cwd": place.worktree, "mcpServers": []}),
        )
        .await;
    assert!(loaded["error"].is_null(), "{loaded}");
    let replayed = json!(client.updates).to_string();
    assert!(replayed.contains("What is this?") && !replayed.contains("<picture"));
    client.prompt(&session, "And in the worktree?").await;
    assert_eq!(client.ended("c1").0, "failed");
    assert!(client.ended("c1").1.contains("use view_image"));
    assert_eq!(client.ended("c2"), ("completed", "Shown to the model."));
    assert!(client.ended("c3").1.contains("not a picture"));
    assert_eq!(client.ended("c4").0, "failed", "it was not given");
    let seen = server.seen();
    assert_eq!(parts(&seen[1]), first, "sent again just as it was");
    assert_eq!(parts(&seen[2])[3..], ["shot.png".to_string(), url.clone()]);
    let kept = std::fs::read_to_string(
        place
            .home
            .join("sessions")
            .join(&session)
            .join("checkpoint.json"),
    )
    .unwrap();
    assert!(!kept.contains(DOT), "the checkpoint holds only its name");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_given_with_a_prompt_can_be_read_but_nothing_beside_it() {
    let place = Place::new();
    let given = place.home.join("given.txt");
    let other = place.home.join("other.txt");
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![
                call("c1", "read_file", json!({"path": given})),
                call("c2", "read_file", json!({"path": other})),
                call("c3", "write_file", json!({"path": given, "contents": "x"})),
            ]),
            Reply::Items(vec![said("Read.")]),
        ],
    );
    let mut client = place.client(&server, Access::Ask);
    std::fs::write(&given, "for you\n").unwrap();
    std::fs::write(&other, "not for you\n").unwrap();
    let session = client.open(&place.worktree).await;
    let uri = url::Url::from_file_path(&given).unwrap();
    client
        .call(
            "session/prompt",
            json!({"sessionId": session, "prompt": [
                {"type": "text", "text": format!("Read {}", given.display())},
                {"type": "resource_link", "name": "given.txt", "uri": uri.as_str()},
            ]}),
        )
        .await;
    assert_eq!(client.ended("c1"), ("completed", "1\tfor you\n"));
    assert_eq!(client.ended("c2").0, "failed");
    assert_eq!(client.ended("c3").0, "failed");
    assert_eq!(std::fs::read_to_string(&given).unwrap(), "for you\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_that_takes_no_pictures_is_told_there_was_one() {
    let refused = || {
        Reply::Status(
            400,
            json!({"error": {"message": "Invalid content type. image_url is only supported by certain models."}}),
        )
    };
    let server = Server::start(
        models(),
        vec![
            refused(),
            Reply::Items(vec![said("I cannot see it.")]),
            refused(),
            Reply::Items(vec![said("Still not.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let session = client.open(&place.worktree).await;
    let ended = client
        .call(
            "session/prompt",
            json!({"sessionId": session, "prompt": [
                {"type": "text", "text": "Look"},
                {"type": "image", "mimeType": "image/png", "data": DOT},
            ]}),
        )
        .await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    client.prompt(&session, "Now?").await;
    assert_eq!(client.said(), "I cannot see it.Still not.");
    let told = parts(&server.seen()[1]);
    assert!(
        told[1].contains("could not be shown") && told[1].contains("certain models"),
        "{told:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_picture_an_mcp_tool_gives_is_shown_to_the_model() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![call("c1", "mcp__gap__look", json!({}))]),
            Reply::Items(vec![said("A dot.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    let script = MCP_SERVER.replace(
        r#"{"type":"text","text":"a gap"}"#,
        &format!(
            r#"{{"type":"text","text":"a gap"}},{{"type":"image","mimeType":"image/png","data":"{DOT}"}}"#
        ),
    );
    let servers = json!([{"name": "gap", "command": "sh", "args": ["-c", script],
        "env": [{"name": "HEARD", "value": place.home.join("heard")}]}]);
    let session = client.open_with(&place.worktree, servers).await;
    client.prompt(&session, "Look").await;
    assert_eq!(client.ended("c1"), ("completed", "a gap"));
    assert_eq!(
        parts(&server.seen()[1]),
        ["a gap".to_string(), format!("data:image/png;base64,{DOT}")]
    );
}

impl Client {
    /// Send a message into the running turn, without waiting for its answer.
    async fn steer(&mut self, text: &str) -> u64 {
        let prompt = json!({"prompt": [{"type": "text", "text": text}]});
        self.ask("_ginka/steer", prompt).await
    }

    /// Read on until an update that `wanted` takes.
    async fn until(&mut self, wanted: impl Fn(&Value) -> bool) {
        loop {
            let message = self.read().await;
            let update = &message["params"]["update"];
            if wanted(update) {
                return;
            }
        }
    }
}

/// The words of the last message the user is shown to have sent.
fn last_asked(request: &Value) -> String {
    let asked = request["input"].as_array().unwrap().iter().rev();
    asked
        .filter(|item| item["role"] == "user")
        .filter_map(|item| item["content"].as_str())
        .find(|text| !text.starts_with("Harness state"))
        .unwrap()
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_into_a_turn_is_read_after_the_step_that_is_running() {
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![
                call(
                    "c1",
                    "run_command",
                    json!({"command": "while [ ! -e go ]; do sleep 0.05; done; echo ran"}),
                ),
                call(
                    "c2",
                    "write_file",
                    json!({"path": "b.txt", "contents": "b"}),
                ),
            ]),
            Reply::Items(vec![said("Stopped at that.")]),
        ],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    let turn = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Go"}]}),
        )
        .await;
    client
        .until(|update| update["sessionUpdate"] == "tool_call")
        .await;
    let first = client.steer("Leave b.txt alone").await;
    let second = client.steer("And be brief").await;
    // An unknown request is answered at once, so the two were taken by now.
    let marker = client.ask("no/such", json!({})).await;
    assert_eq!(client.read().await["id"], marker, "neither is answered yet");
    std::fs::write(place.worktree.join("go"), "").unwrap();

    assert!(client.answer(first).await["result"].is_object());
    assert!(client.answer(second).await["result"].is_object());
    assert_eq!(client.said(), "", "answered before the model goes on");
    let ended = client.answer(turn).await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(client.said(), "Stopped at that.");
    assert_eq!(client.ended("c1").0, "completed");
    assert!(
        !place.worktree.join("b.txt").exists(),
        "a step that had not begun is left out"
    );
    let seen = server.seen();
    assert_eq!(last_asked(&seen[1]), "And be brief");
    assert!(seen[1].to_string().contains("Leave b.txt alone"));
    assert!(result_of(&seen[1], "c2").contains("TOOL_NOT_STARTED"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_while_the_model_thinks_makes_it_start_again() {
    let server = Server::start(
        models(),
        vec![Reply::Silence, Reply::Items(vec![said("Blue, then.")])],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Ask);
    // Sent before there is a conversation: it waits for the first prompt.
    let early = client.steer("Use tabs").await;
    let session = client.open(&place.worktree).await;
    let turn = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Red"}]}),
        )
        .await;
    assert!(client.answer(early).await["result"].is_object());
    while server.seen().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let blue = client.steer("No, blue").await;
    assert!(client.answer(blue).await["result"].is_object());
    let ended = client.answer(turn).await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    assert_eq!(client.said(), "Blue, then.");
    let seen = server.seen();
    assert_eq!(last_asked(&seen[0]), "Use tabs");
    assert_eq!(last_asked(&seen[1]), "No, blue");

    // The turn is over, and the client is told so rather than left waiting.
    let late = client.steer("Or green").await;
    assert!(client.answer(late).await["error"].is_object());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_model_was_never_given_is_handed_back() {
    let server = Server::start(
        models(),
        vec![Reply::Items(vec![call(
            "c1",
            "run_command",
            json!({"command": "sleep 60"}),
        )])],
    );
    let place = Place::new();
    let mut client = place.client(&server, Access::Auto);
    let session = client.open(&place.worktree).await;
    let turn = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Go"}]}),
        )
        .await;
    client
        .until(|update| update["sessionUpdate"] == "tool_call")
        .await;
    let steered = client.steer("Something else").await;
    client
        .write(json!({"jsonrpc": "2.0", "method": "session/cancel",
            "params": {"sessionId": session}}))
        .await;
    assert!(client.answer(steered).await["error"].is_object());
    assert_eq!(
        client.answer(turn).await["result"]["stopReason"],
        "cancelled"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_sent_into_a_turn_can_be_read_and_a_picture_seen() {
    let place = Place::new();
    let given = place.home.join("given.txt");
    let server = Server::start(
        models(),
        vec![
            Reply::Silence,
            Reply::Items(vec![call("c1", "read_file", json!({"path": given}))]),
            Reply::Items(vec![said("Read.")]),
        ],
    );
    let mut client = place.client(&server, Access::Ask);
    std::fs::write(&given, "for you\n").unwrap();
    let session = client.open(&place.worktree).await;
    let turn = client
        .ask(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "Go"}]}),
        )
        .await;
    while server.seen().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let uri = url::Url::from_file_path(&given).unwrap();
    client
        .ask(
            "_ginka/steer",
            json!({"prompt": [
                {"type": "text", "text": "See these"},
                {"type": "resource_link", "name": "given.txt", "uri": uri.as_str()},
                {"type": "image", "mimeType": "image/png", "data": DOT},
            ]}),
        )
        .await;
    client.answer(turn).await;
    assert_eq!(client.ended("c1"), ("completed", "1\tfor you\n"));
    assert_eq!(
        parts(&server.seen()[1])[1],
        format!("data:image/png;base64,{DOT}")
    );
    let kept = place
        .home
        .join("sessions")
        .join(&session)
        .join("session.json");
    assert!(
        std::fs::read_to_string(kept).unwrap().contains("given.txt"),
        "it can be read in later turns too"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_projects_other_folders_are_as_open_as_the_worktree() {
    let place = Place::new();
    let beside = place.worktree.parent().unwrap().canonicalize().unwrap();
    let web = beside.join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("page.html"), "one title\n").unwrap();
    std::fs::write(beside.join("secret"), "secret").unwrap();
    let ran = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&web)
        .status()
        .unwrap();
    assert!(ran.success());
    let server = Server::start(
        models(),
        vec![
            Reply::Items(vec![
                call("a", "list_files", json!({"path": web})),
                call("b", "search", json!({"pattern": "title", "path": web})),
                call(
                    "c",
                    "write_file",
                    json!({"path": web.join("new.html"), "contents": "two"}),
                ),
                call(
                    "d",
                    "write_file",
                    json!({"path": web.join(".git/hooks/pre-commit"), "contents": "x"}),
                ),
                call("e", "read_file", json!({"path": web.join("../secret")})),
            ]),
            Reply::Items(vec![said("Done.")]),
        ],
    );
    let mut client = place.client(&server, Access::Auto);
    let opened = client
        .call(
            "session/new",
            json!({"cwd": place.worktree, "mcpServers": [], "additionalDirectories": [web]}),
        )
        .await;
    let session = opened["result"]["sessionId"].as_str().unwrap().to_string();
    let ended = client.prompt(&session, "Look").await;
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");

    // Named so that what is listed can be given straight back.
    let page = web.join("page.html").display().to_string();
    assert_eq!(client.ended("a").1, format!("{page}\n"));
    assert_eq!(client.ended("b").1, format!("{page}:1: one title\n"));
    assert_eq!(
        std::fs::read_to_string(web.join("new.html")).unwrap(),
        "two"
    );
    assert!(client.ended("d").1.contains("git's own files"));
    assert!(client.ended("e").1.contains("outside the worktree"));
    let system = server.seen()[0].to_string();
    assert!(system.contains(&web.display().to_string()), "it is told");
}
