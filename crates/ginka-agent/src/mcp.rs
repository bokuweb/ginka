//! The MCP servers the client hands over, and their tools.
//!
//! Only servers on standard input and output, which is all Ginka hands out.
//! They start with the first prompt, not when a conversation is opened: one
//! can be opened just to ask which models there are.

use crate::tools::{Running, fitted};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// The protocol version asked for. A server that speaks another says so, and
/// what is used here is the same in all of them.
const PROTOCOL_VERSION: &str = "2025-06-18";
/// How long a server has to start and say what it can do.
const START_WITHIN: Duration = Duration::from_secs(30);
/// How long one call may take. Long, because a tool can wait for the user.
const CALL_WITHIN: Duration = Duration::from_secs(3600);
/// The most tools offered: the model's server takes 128 in all.
const MOST_TOOLS: usize = 115;
/// The longest name the model's server takes.
const LONGEST_NAME: usize = 64;
/// How much a server may say about itself.
const MOST_INSTRUCTIONS: usize = 4 * 1024;
/// The server that is Ginka's own (`ginka_core::tools`).
pub const OWN_SERVER: &str = "ginka";

/// A server to start, as the client describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    /// What the client calls it.
    pub name: String,
    command: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl Described {
    /// The servers in a request's `mcpServers`. One that is reached over the
    /// network has no command, and the client was told none is taken.
    pub fn all(servers: &Value) -> Vec<Self> {
        let string = |value: &Value| value.as_str().map(str::to_string);
        servers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|server| {
                Some(Self {
                    name: string(&server["name"])?,
                    command: string(&server["command"])?,
                    args: server["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(string)
                        .collect(),
                    env: server["env"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| {
                            Some((string(&entry["name"])?, string(&entry["value"])?))
                        })
                        .collect(),
                })
            })
            .collect()
    }
}

/// What a tool answered.
pub struct Answered {
    /// The text of it.
    pub text: String,
    /// The pictures in it.
    pub pictures: Vec<Vec<u8>>,
    /// Whether the tool says that it failed.
    pub failed: bool,
}

type Waiting = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

/// One running server. Stopped, with what it started, when this is dropped.
pub struct Server {
    name: String,
    /// What it says about itself.
    instructions: Option<String>,
    tools: Vec<Value>,
    lines: mpsc::UnboundedSender<String>,
    /// The calls waiting for an answer; `None` once the server is gone.
    waiting: Arc<Mutex<Option<Waiting>>>,
    next_id: AtomicU64,
    pid: u32,
    running: Running,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Server {
    /// Start a server and learn its tools.
    pub async fn start(
        described: &Described,
        cwd: &Path,
        running: &Running,
    ) -> Result<Self, String> {
        let mut command = tokio::process::Command::new(&described.command);
        command
            .args(&described.args)
            .envs(described.env.iter().map(|(name, value)| (name, value)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command
            .spawn()
            .map_err(|error| format!("could not start {}: {error}", described.command))?;
        let pid = child.id().ok_or("it ended at once")?;
        running.add(pid);
        let (lines, mut queued) = mpsc::unbounded_channel::<String>();
        let waiting = Arc::new(Mutex::new(Some(Waiting::new())));
        // From here on, leaving early stops it.
        let mut server = Self {
            name: described.name.clone(),
            instructions: None,
            tools: Vec::new(),
            lines,
            waiting: waiting.clone(),
            next_id: AtomicU64::new(1),
            pid,
            running: running.clone(),
        };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("it has no input or output".to_string());
        };
        tokio::spawn(async move {
            while let Some(line) = queued.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let replies = server.lines.downgrade();
        tokio::spawn(async move {
            let mut said = BufReader::new(stdout).split(b'\n');
            while let Ok(Some(line)) = said.next_segment().await {
                if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                    heard(message, &waiting, &replies);
                }
            }
            // Dropping what waits answers it.
            lock(&waiting).take();
            let _ = child.wait().await;
        });
        tokio::time::timeout(START_WITHIN, server.introduce())
            .await
            .map_err(|_| format!("it did not answer in {} seconds", START_WITHIN.as_secs()))??;
        Ok(server)
    }

    async fn introduce(&mut self) -> Result<(), String> {
        let hello = self
            .ask(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {"name": "ginka-agent", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
            .1
            .await?;
        self.instructions = hello["instructions"]
            .as_str()
            .map(|text| cut(text.trim(), MOST_INSTRUCTIONS))
            .filter(|text| !text.is_empty());
        self.tell("notifications/initialized", json!({}));
        if hello["capabilities"].get("tools").is_none() {
            return Ok(());
        }
        let mut next = json!({});
        loop {
            let mut page = self.ask("tools/list", next).1.await?;
            if let Some(tools) = page["tools"].as_array_mut() {
                self.tools.append(tools);
            }
            // The time there is to start ends a list that never does.
            match page["nextCursor"].as_str() {
                Some(cursor) => next = json!({"cursor": cursor}),
                None => return Ok(()),
            }
        }
    }

    /// Whether it still runs.
    pub fn is_alive(&self) -> bool {
        lock(&self.waiting).is_some()
    }

    fn tell(&self, method: &str, params: Value) {
        let _ = self.lines.send(format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "method": method, "params": params})
        ));
    }

    /// Ask something: the request's id, and the answer to wait for.
    fn ask(
        &self,
        method: &str,
        params: Value,
    ) -> (
        u64,
        impl Future<Output = Result<Value, String>> + Send + use<>,
    ) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = oneshot::channel();
        // Not put down when the server is gone, so the answer is that it is.
        if let Some(waiting) = &mut *lock(&self.waiting) {
            waiting.insert(id, sender);
        }
        let _ = self.lines.send(format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        ));
        let gone = format!("the MCP server {} has stopped", self.name);
        (id, async move { answer.await.unwrap_or(Err(gone)) })
    }

    async fn call(
        &self,
        tool: &str,
        arguments: &Value,
        cancel: &CancellationToken,
    ) -> Result<Answered, String> {
        let (id, answer) = self.ask("tools/call", json!({"name": tool, "arguments": arguments}));
        let why = tokio::select! {
            biased;
            answer = answer => return answer.map(|result| answered(&result)),
            () = cancel.cancelled() => "the turn was cancelled",
            () = tokio::time::sleep(CALL_WITHIN) => "it took too long",
        };
        if let Some(waiting) = &mut *lock(&self.waiting) {
            waiting.remove(&id);
        }
        self.tell(
            "notifications/cancelled",
            json!({"requestId": id, "reason": why}),
        );
        Err(format!("given up: {why}"))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.running.stop_one(self.pid);
    }
}

/// One message from a server.
fn heard(
    message: Value,
    waiting: &Mutex<Option<Waiting>>,
    replies: &mpsc::WeakUnboundedSender<String>,
) {
    let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
        return;
    };
    if let Some(method) = message["method"].as_str() {
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        if method == "ping" {
            reply["result"] = json!({});
        } else {
            reply["error"] =
                json!({"code": -32601, "message": format!("{method} is not supported")});
        }
        if let Some(replies) = replies.upgrade() {
            let _ = replies.send(format!("{reply}\n"));
        }
        return;
    }
    let sender = id
        .as_u64()
        .and_then(|id| lock(waiting).as_mut()?.remove(&id));
    if let Some(sender) = sender {
        let _ = sender.send(match message.get("error") {
            Some(error) => Err(error["message"]
                .as_str()
                .unwrap_or("it refused, without saying why")
                .to_string()),
            None => Ok(message["result"].clone()),
        });
    }
}

/// A tool's answer as text and pictures, which is all the model is given.
fn answered(result: &Value) -> Answered {
    let mut pictures = Vec::new();
    let mut parts: Vec<String> = result["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| match block["type"].as_str()? {
            "text" => block["text"].as_str().map(str::to_string),
            "resource" => Some(match block["resource"]["text"].as_str() {
                Some(text) => text.to_string(),
                None => format!("({}, not shown)", block["resource"]["uri"]),
            }),
            "image" => match BASE64.decode(block["data"].as_str()?) {
                Ok(picture) => {
                    pictures.push(picture);
                    None
                }
                Err(_) => Some("(a picture that cannot be read)".to_string()),
            },
            "resource_link" => Some(format!("({})", block["uri"])),
            kind => Some(format!("({kind}, which cannot be shown here)")),
        })
        .collect();
    if parts.is_empty()
        && let Some(value) = result.get("structuredContent")
    {
        parts.push(value.to_string());
    }
    let text = parts.join("\n");
    Answered {
        text: if text.trim().is_empty() && !pictures.is_empty() {
            "(a picture)".to_string()
        } else if text.trim().is_empty() {
            "(no output)".to_string()
        } else {
            fitted(&text)
        },
        pictures,
        failed: result["isError"] == true,
    }
}

/// One tool of one server, as the model is offered it.
#[derive(Debug, Clone)]
pub struct Tool {
    /// The name the model calls it by.
    pub public: String,
    /// The server it is on.
    pub server: String,
    /// Its name there.
    pub name: String,
    /// What the server says it does.
    pub description: String,
    /// Its arguments, as a schema the model's server takes.
    pub schema: Value,
    /// Whether the server says that it only reads. The user chose the server
    /// and it runs as them, so it is taken at its word.
    pub reads: bool,
}

impl Tool {
    /// Whether it asks the user itself: Ginka's browser does, in the browser.
    pub fn asks_itself(&self) -> bool {
        self.server == OWN_SERVER && self.name == "ginka_browser"
    }
}

/// The servers of a conversation.
#[derive(Default)]
pub struct Servers {
    servers: Vec<Arc<Server>>,
    tools: Vec<Tool>,
    left_out: usize,
}

impl Servers {
    /// What these servers offer. `taken` says whether the engine can use a
    /// tool; one it cannot is left out, and the rest still work.
    pub fn new(servers: Vec<Arc<Server>>, taken: impl Fn(&Tool) -> bool) -> Self {
        let mut names = BTreeSet::new();
        let mut tools = Vec::new();
        for server in &servers {
            for described in &server.tools {
                let Some(name) = described["name"].as_str() else {
                    continue;
                };
                let tool = Tool {
                    public: public_name(&server.name, name, &names),
                    server: server.name.clone(),
                    name: name.to_string(),
                    description: described["description"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    schema: arguments(&described["inputSchema"]),
                    reads: described.pointer("/annotations/readOnlyHint") == Some(&json!(true)),
                };
                if taken(&tool) {
                    names.insert(tool.public.clone());
                    tools.push(tool);
                }
            }
        }
        let left_out = tools.len().saturating_sub(MOST_TOOLS);
        tools.truncate(MOST_TOOLS);
        Self {
            servers,
            tools,
            left_out,
        }
    }

    /// Whether every server still runs.
    pub fn are_alive(&self) -> bool {
        self.servers.iter().all(|server| server.is_alive())
    }

    /// Every tool there is.
    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    /// The tool the model calls `public`.
    pub fn tool(&self, public: &str) -> Option<&Tool> {
        self.tools.iter().find(|tool| tool.public == public)
    }

    /// Call a tool. What is wrong, when it gave no answer, is for the model.
    pub async fn call(
        &self,
        tool: &Tool,
        arguments: &Value,
        cancel: &CancellationToken,
    ) -> Result<Answered, String> {
        match self
            .servers
            .iter()
            .find(|server| server.name == tool.server)
        {
            Some(server) => server.call(&tool.name, arguments, cancel).await,
            None => Err(format!("there is no MCP server {}", tool.server)),
        }
    }

    /// What the model is told about them beside the tools.
    pub fn instructions(&self) -> String {
        let mut text: String = self
            .servers
            .iter()
            .filter_map(|server| {
                let said = server.instructions.as_ref()?;
                Some(format!("\n\nAbout the {} tools: {said}", server.name))
            })
            .collect();
        if self.left_out > 0 {
            text.push_str(&format!(
                "\n\n{} more tools of these servers are left out: there are too many.",
                self.left_out
            ));
        }
        text
    }
}

/// `mcp__<server>__<tool>`, as other agents name them, in the letters and the
/// length the model's server takes, and unlike every name in `taken`.
fn public_name(server: &str, tool: &str, taken: &BTreeSet<String>) -> String {
    let name: String = format!("mcp__{server}__{tool}")
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => c,
            _ => '_',
        })
        .take(LONGEST_NAME)
        .collect();
    if !taken.contains(&name) {
        return name;
    }
    (2..)
        .map(|number| {
            let end = format!("_{number}");
            format!("{}{end}", &name[..name.len().min(LONGEST_NAME - end.len())])
        })
        .find(|name| !taken.contains(name))
        .unwrap_or_default()
}

/// A tool's schema as the model's server takes it: an object that says so,
/// with nothing beside its properties that chooses between several. The MCP
/// server checks what it is given itself.
fn arguments(schema: &Value) -> Value {
    let mut schema = schema.as_object().cloned().unwrap_or_else(Map::new);
    for choice in ["anyOf", "oneOf", "allOf", "not", "enum", "$schema"] {
        schema.remove(choice);
    }
    schema.insert("type".to_string(), json!("object"));
    if !schema.get("properties").is_some_and(Value::is_object) {
        schema.insert("properties".to_string(), json!({}));
    }
    Value::Object(schema)
}

fn cut(text: &str, most: usize) -> String {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_ones_the_models_server_takes_and_never_the_same() {
        let mut taken = BTreeSet::new();
        assert_eq!(
            public_name("ginka", "ginka_browser", &taken),
            "mcp__ginka__ginka_browser"
        );
        let first = public_name("my server", "do.it", &taken);
        assert_eq!(first, "mcp__my_server__do_it");
        taken.insert(first);
        assert_eq!(
            public_name("my_server", "do it", &taken),
            "mcp__my_server__do_it_2"
        );
        let long = public_name("s", &"x".repeat(100), &taken);
        assert_eq!(long.len(), 64);
        taken.insert(long.clone());
        let other = public_name("s", &"x".repeat(101), &taken);
        assert!(other.len() == 64 && other != long, "{other}");
    }

    #[test]
    fn a_schema_is_an_object_without_choices_at_its_top() {
        assert_eq!(
            arguments(&Value::Null),
            json!({"type": "object", "properties": {}})
        );
        assert_eq!(
            arguments(&json!({
                "$schema": "x",
                "properties": {"a": {"anyOf": [{"type": "string"}]}},
                "oneOf": [{"required": ["a"]}],
            })),
            json!({"type": "object", "properties": {"a": {"anyOf": [{"type": "string"}]}}})
        );
    }

    #[test]
    fn an_answer_is_text_whatever_it_was_made_of() {
        let text = |result: Value| answered(&result).text;
        assert_eq!(
            text(json!({"content": [
                {"type": "text", "text": "one"},
                {"type": "audio", "data": "aaaa", "mimeType": "audio/wav"},
            ]})),
            "one\n(audio, which cannot be shown here)"
        );
        let seen = answered(&json!({"content": [{"type": "image", "data": "aGk="}]}));
        assert_eq!(
            (seen.text.as_str(), &seen.pictures[0][..]),
            ("(a picture)", &b"hi"[..])
        );
        assert_eq!(
            text(json!({"content": [], "structuredContent": {"a": 1}})),
            r#"{"a":1}"#
        );
        assert_eq!(text(json!({})), "(no output)");
        assert!(answered(&json!({"content": [], "isError": true})).failed);
    }
}
