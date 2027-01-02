//! Codex turns over `codex app-server`, where Codex can ask before it acts.
//!
//! `codex exec` runs a turn to the end on its own: a command its approval
//! policy would ask about is refused, and nothing can be said back. The app
//! server is the same agent behind JSON-RPC 2.0 on stdio, and it *asks* —
//! `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`
//! and `item/tool/requestUserInput` arrive as requests the client answers.
//! Each becomes the card the transcript already draws, and the reader's
//! choice goes back as that request's result.
//!
//! A turn is one process, as with every driver: `initialize`, then
//! `thread/start` (or `thread/resume` for a conversation Codex already has, or
//! `thread/fork` for the first turn of a fork of one),
//! then one `turn/start` once the thread's id is known, whose
//! `turn/completed` ends the turn. A message sent meanwhile is a `turn/steer`,
//! which Codex takes at once and gives the model after the step that is
//! running; it says so with a `userMessage` item. The shapes are pinned by lines recorded
//! from Codex 0.154 (`tests` below) and checked against the protocol's own
//! JSON Schema (`codex app-server generate-json-schema`).
//!
//! The server marks itself experimental, so [`super::codex::CodexDriver`]
//! keeps `codex exec` as the transport a setting can fall back to.

use super::{ActivityItem, ParseState, SessionSpec, TurnAt};
use crate::approval::Subject;
use ginka_protocol::AgentEvent;
use ginka_protocol::model::SessionState;
use ginka_protocol::provider::AccessMode;
use ginka_protocol::{ContextUsage, Usage};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// JSON-RPC's "method not found", for requests this client does not serve.
const METHOD_NOT_FOUND: i64 = -32601;

pub use crate::driver::{ALLOW, ALLOW_SESSION, DENY};

/// How long a command is shown in a card before it is cut.
const SHOWN_CHARS: usize = 400;

/// This transport's half of one turn's exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppState {
    /// Set by [`begin`]: the lines that follow are the app server's.
    pub active: bool,
    prompt: String,
    cwd: String,
    model: Option<String>,
    effort: Option<String>,
    service_tier: Option<String>,
    access: AccessMode,
    /// The thread to continue, when this turn continues one.
    resume: Option<String>,
    next_id: u64,
    /// Branch [`AppState::resume`] rather than continue it.
    fork: bool,
    /// Do not keep the thread ([`SessionSpec::throwaway`]).
    throwaway: bool,
    /// The `thread/start`, `thread/resume` or `thread/fork` in flight.
    thread: Option<u64>,
    /// The project's other folders, which the sandbox lets it write in.
    folders: Vec<std::path::PathBuf>,
    /// Whether [`AppState::thread`] is a resume, which falls back to a new
    /// thread when Codex no longer has the old one.
    resuming: bool,
    /// The `turn/start` in flight.
    turn: Option<u64>,
    /// Messages whose text already arrived as deltas, so their completion
    /// does not say it twice.
    streamed: BTreeSet<String>,
    /// The files each edit touches, from when it started, for its card.
    files: BTreeMap<String, Vec<String>>,
    /// Messages Codex took into the turn and has not given the model yet.
    taken: VecDeque<u64>,
    /// How many unnamed messages the model was given, the prompt first.
    unnamed: usize,
}

impl AppState {
    fn request(&mut self, method: &str, params: Value) -> (u64, String) {
        self.next_id += 1;
        let id = self.next_id;
        (
            id,
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        )
    }

    /// Open the thread: continue the old one when there is one.
    fn open(&mut self) -> String {
        let (sandbox, approval) = policy(self.access);
        let mut params = json!({
            "cwd": self.cwd,
            "sandbox": sandbox,
            "approvalPolicy": approval,
        });
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        if let Some(tier) = &self.service_tier {
            params["serviceTier"] = json!(tier);
        }
        let method = match &self.resume {
            Some(thread) => {
                params["threadId"] = json!(thread);
                self.resuming = true;
                if self.fork {
                    "thread/fork"
                } else {
                    "thread/resume"
                }
            }
            None => {
                self.resuming = false;
                if self.throwaway {
                    params["ephemeral"] = json!(true);
                }
                "thread/start"
            }
        };
        let (id, line) = self.request(method, params);
        self.thread = Some(id);
        line
    }

    /// Send the prompt into the thread that is now open, which runs in
    /// `sandbox`. The other folders are added to that one: named when the
    /// thread is opened, they would replace those in the user's own
    /// configuration.
    fn start_turn(&mut self, thread: &str, sandbox: Option<&Value>) -> String {
        let mut params = json!({
            "threadId": thread,
            "input": [{"type": "text", "text": self.prompt}],
        });
        if let Some(effort) = &self.effort {
            params["effort"] = json!(effort);
        }
        if let Some(sandbox) = sandbox
            && sandbox["type"] == "workspaceWrite"
            && !self.folders.is_empty()
        {
            let mut sandbox = sandbox.clone();
            let mut roots = sandbox["writableRoots"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for folder in self.folders.iter().map(|folder| json!(folder)) {
                if !roots.contains(&folder) {
                    roots.push(folder);
                }
            }
            sandbox["writableRoots"] = Value::Array(roots);
            params["sandboxPolicy"] = sandbox;
        }
        let (id, line) = self.request("turn/start", params);
        self.turn = Some(id);
        line
    }
}

/// The sandbox and approval policy an access mode means to Codex.
///
/// `ask` edits and runs inside the worktree's sandbox and asks to leave it;
/// `read-only` asks when the agent wants more than reading; `auto` never asks
/// and never leaves; `full` has no sandbox. `untrusted` is not `ask`: Codex
/// then asks about every edit and nearly every command, reads included.
pub fn policy(access: AccessMode) -> (&'static str, &'static str) {
    match access {
        AccessMode::ReadOnly => ("read-only", "on-request"),
        AccessMode::Ask => ("workspace-write", "on-request"),
        AccessMode::Auto => ("workspace-write", "never"),
        AccessMode::Full => ("danger-full-access", "never"),
    }
}

/// The message `id` for the turn that is running.
pub fn steer(id: u64, text: &str, at: &TurnAt) -> String {
    let id = super::steer_id(id);
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/steer",
        "params": {
            "threadId": at.thread,
            "expectedTurnId": at.turn,
            // Comes back on the item that says the model was given it.
            "clientUserMessageId": id,
            "input": [{"type": "text", "text": text}],
        },
    })
    .to_string()
}

/// The model was given a message: the prompt, or one sent into the turn.
fn given(item: &Value, turn: &Value, state: &mut ParseState) {
    let named = item.get("clientId");
    if let Some(id) = named.and_then(super::steered_id) {
        state.codex.taken.retain(|taken| *taken != id);
        state.steered.push((id, true));
        return;
    }
    let ours = state
        .turn_at
        .as_ref()
        .is_some_and(|at| turn.as_str() == Some(at.turn.as_str()));
    // An older Codex (0.120 did) names none of them. It gives them in the
    // order it took them, after the prompt.
    if named.is_none() && ours {
        state.codex.unnamed += 1;
        if state.codex.unnamed > 1
            && let Some(id) = state.codex.taken.pop_front()
        {
            state.steered.push((id, true));
        }
    }
}

/// The lines that open a turn, with its state set up for what comes back.
pub fn begin(spec: &SessionSpec, resume: Option<&str>, state: &mut ParseState) -> Vec<String> {
    let app = &mut state.codex;
    *app = AppState {
        active: true,
        prompt: match resume {
            Some(_) => spec.agent_prompt(),
            None => spec.prompt_naming_folders(),
        },
        folders: spec.folders.clone(),
        cwd: spec.workspace_path.display().to_string(),
        model: spec.model.clone(),
        effort: spec.reasoning_effort.clone(),
        service_tier: spec.service_tier.clone(),
        access: spec.access_mode,
        resume: resume.map(str::to_string),
        fork: spec.fork_thread,
        throwaway: spec.throwaway,
        ..AppState::default()
    };
    let (_, initialize) = app.request(
        "initialize",
        json!({"clientInfo": {"name": "ginka", "title": "Ginka", "version": env!("CARGO_PKG_VERSION")}}),
    );
    let initialized = json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}).to_string();
    // The server takes requests in order, so the thread can be asked for
    // before `initialize` has been answered.
    let open = app.open();
    vec![initialize, initialized, open]
}

/// One line from the app server.
pub fn parse(value: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    if value.get("jsonrpc").is_none() && value.get("id").is_none() && value.get("method").is_none()
    {
        state.unrecognized += 1;
        return Vec::new();
    }
    state.recognized += 1;
    let method = value.get("method").and_then(Value::as_str);
    let id = value.get("id").filter(|id| !id.is_null());
    match (method, id) {
        (None, Some(id)) => match super::steered_id(id) {
            // Taken is not given: that is said by the message's own item.
            Some(message) if value.get("result").is_some() => {
                state.codex.taken.push_back(message);
                Vec::new()
            }
            Some(message) => {
                state.steered.push((message, false));
                Vec::new()
            }
            None => answer(id.as_u64(), value, state),
        },
        (Some(method), Some(id)) => server_request(method, id, &value["params"], state),
        (Some(method), None) => notification(method, &value["params"], state),
        (None, None) => Vec::new(),
    }
}

/// The result of one of this client's own requests.
fn answer(id: Option<u64>, value: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let error = value.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Codex refused the request")
            .to_string()
    });
    let mine = |asked: Option<u64>| id.is_some() && id == asked;
    if mine(state.codex.thread) {
        if let Some(error) = error {
            if !state.codex.resuming {
                return failed(state, error);
            }
            // A thread Codex no longer has: start a new one with what the
            // prompt says rather than fail the turn.
            state.codex.resume = None;
            state.vendor_session_id = None;
            let line = state.codex.open();
            state.outbox.push(line);
            return Vec::new();
        }
        let Some(thread) = value
            .pointer("/result/thread/id")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return failed(state, "Codex opened no thread".to_string());
        };
        state.vendor_session_id = Some(thread.clone());
        let line = state
            .codex
            .start_turn(&thread, value.pointer("/result/sandbox"));
        state.outbox.push(line);
        return vec![AgentEvent::Connected {
            session_id: Some(thread),
            model: value
                .pointer("/result/model")
                .and_then(Value::as_str)
                .map(str::to_string),
        }];
    }
    if mine(state.codex.turn)
        && let Some(error) = error
    {
        return failed(state, error);
    }
    Vec::new()
}

/// A turn that cannot go on: closed, and said why.
fn failed(state: &mut ParseState, summary: String) -> Vec<AgentEvent> {
    state.turn += 1;
    vec![
        AgentEvent::TurnEnd { turn: state.turn },
        AgentEvent::SessionResult {
            state: SessionState::Failed,
            summary: Some(summary),
        },
    ]
}

/// Codex asking the client something: a card, or a refusal for what this
/// client never offered.
fn server_request(
    method: &str,
    id: &Value,
    params: &Value,
    state: &mut ParseState,
) -> Vec<AgentEvent> {
    let field = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .filter(|reason| !reason.trim().is_empty());
    let card = |kind: &str, extra: Value| {
        let mut card = json!({"rpc": id, "kind": kind});
        if let (Some(card), Some(extra)) = (card.as_object_mut(), extra.as_object()) {
            card.extend(extra.clone());
        }
        card.to_string()
    };
    let with_reason = |text: String| match reason {
        Some(reason) => format!("{text}\n{reason}"),
        None => text,
    };
    match method {
        "item/commandExecution/requestApproval" => vec![AgentEvent::AskUser {
            id: card(
                "command",
                match standing_command(params, &state.codex.cwd) {
                    Some(command) => json!({"standing": command}),
                    None => json!({}),
                },
            ),
            question: with_reason(format!(
                "Codex wants to run:\n{}",
                cut(&asked_command(params))
            )),
            options: vec![ALLOW.into(), ALLOW_SESSION.into(), DENY.into()],
            questions: Vec::new(),
        }],
        "item/fileChange/requestApproval" => {
            let known = state.codex.files.get(field("itemId")).cloned();
            // Asked to open a whole directory, the files are not the whole of
            // what is allowed, so they are not what is remembered.
            let extra = match &known {
                Some(files) if params.get("grantRoot").is_none_or(Value::is_null) => {
                    json!({"files": files})
                }
                _ => json!({}),
            };
            let files = known
                .map(|files| files.join("\n"))
                .filter(|files| !files.is_empty())
                .or_else(|| {
                    params
                        .get("grantRoot")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "files in the workspace".to_string());
            vec![AgentEvent::AskUser {
                id: card("file", extra),
                question: with_reason(format!("Codex wants to change:\n{files}")),
                options: vec![ALLOW.into(), ALLOW_SESSION.into(), DENY.into()],
                questions: Vec::new(),
            }]
        }
        "item/tool/requestUserInput" => {
            let asked = params.get("questions");
            let questions = super::questions_in(asked);
            // Answers go back by each question's id; the card keeps the id
            // beside the text the form answers by.
            let ids: Vec<Value> = asked
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|question| {
                    Some(json!({
                        "id": question.get("id")?.as_str()?,
                        "question": question.get("question").and_then(Value::as_str).unwrap_or_default(),
                    }))
                })
                .collect();
            vec![AgentEvent::AskUser {
                id: card("input", json!({"questions": ids})),
                question: questions
                    .iter()
                    .map(|question| question.question.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                options: match questions.as_slice() {
                    [only] => only
                        .options
                        .iter()
                        .map(|choice| choice.label.clone())
                        .collect(),
                    _ => Vec::new(),
                },
                questions,
            }]
        }
        _ => {
            state.outbox.push(
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": METHOD_NOT_FOUND, "message": "not supported by this client"},
                })
                .to_string(),
            );
            Vec::new()
        }
    }
}

/// The command a request could be allowed for good: a plain one, run where
/// the session works, that the card shows whole. Codex also asks about typing
/// into a running command and about reaching a host; those are asked each
/// time.
fn standing_command<'a>(params: &'a Value, workspace: &str) -> Option<&'a str> {
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    let absent = |key: &str| match params.get(key) {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items.is_empty(),
        Some(_) => false,
    };
    let command = text("command")?;
    // The card shows the command as Codex parsed it, which can leave things
    // out. What is allowed for good is the one that runs.
    let shown = asked_command(params);
    let whole = command == shown || in_shell(command) == Some(shown.as_str());
    (whole
        && text("kind").is_none_or(|kind| kind == "command")
        && text("cwd").is_none_or(|cwd| cwd == workspace)
        && text("environmentId").is_none_or(|environment| environment == "local")
        && absent("networkApprovalContext")
        && absent("proposedNetworkPolicyAmendments"))
    .then_some(command)
}

/// The command inside the login shell Codex wraps it in, when it was quoted
/// without having to change it.
fn in_shell(command: &str) -> Option<&str> {
    let (shell, inner) = command
        .split_once(" -lc ")
        .or_else(|| command.split_once(" -c "))?;
    if shell.contains(char::is_whitespace) {
        return None;
    }
    Some(
        inner
            .strip_prefix('\'')
            .and_then(|inner| inner.strip_suffix('\''))
            .filter(|inner| !inner.contains('\''))
            .unwrap_or(inner),
    )
}

/// What a card asks, when it can be allowed for good.
pub fn standing(card: &str) -> Option<Subject> {
    let card: Value = serde_json::from_str(card).ok()?;
    Subject::command(card.get("standing")?.as_str()?)
}

/// What allowing a card for the session allows again: that command, or edits
/// to those files.
pub fn session_grants(card: &str) -> Vec<String> {
    let Ok(card) = serde_json::from_str::<Value>(card) else {
        return Vec::new();
    };
    if let Some(command) = card.get("standing").and_then(Value::as_str) {
        return vec![format!("command:{command}")];
    }
    card.get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|file| format!("file:{file}"))
        .collect()
}

/// The line that answers a card, from the id it carried and what was chosen.
pub fn response(card: &str, answer: &str) -> Option<String> {
    let card: Value = serde_json::from_str(card).ok()?;
    let id = card.get("rpc")?.clone();
    let answer = answer.trim();
    let result = match card.get("kind")?.as_str()? {
        "command" | "file" => json!({"decision": match answer {
            ALLOW => "accept",
            ALLOW_SESSION => "acceptForSession",
            // Anything else refuses: a stale or odd answer must never let a
            // command run.
            _ => "decline",
        }}),
        "input" => {
            // One answer each when the form answered them, the same words for
            // all when they were answered in words.
            let structured = ginka_protocol::question::Answers::decode(answer);
            let answers: serde_json::Map<String, Value> = card
                .get("questions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|question| {
                    // Written as `{id, question}`; a bare id is how a card
                    // written by an earlier build said it.
                    let (id, text) = match question {
                        Value::String(id) => (id.as_str(), ""),
                        _ => (
                            question.get("id")?.as_str()?,
                            question
                                .get("question")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        ),
                    };
                    let given: Vec<String> = match &structured {
                        Some(answers) => answers.answers.get(text).cloned().unwrap_or_default(),
                        None => vec![answer.to_string()],
                    };
                    Some((id.to_string(), json!({"answers": given})))
                })
                .collect();
            json!({"answers": answers})
        }
        _ => return None,
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
}

/// Something the server reports as the turn goes.
fn notification(method: &str, params: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    match method {
        "item/agentMessage/delta" => {
            let Some(text) = params.get("delta").and_then(Value::as_str) else {
                return Vec::new();
            };
            if let Some(item) = params.get("itemId").and_then(Value::as_str) {
                state.codex.streamed.insert(item.to_string());
            }
            state.streaming = true;
            vec![AgentEvent::TextDelta {
                text: text.to_string(),
            }]
        }
        "item/started" => params
            .get("item")
            .map(|item| started(item, state))
            .unwrap_or_default(),
        "item/completed" => {
            let item = params.get("item").unwrap_or(&Value::Null);
            if item.get("type").and_then(Value::as_str) == Some("userMessage") {
                given(item, &params["turnId"], state);
            }
            completed(item, state)
        }
        "turn/started" => {
            let thread = params.get("threadId").and_then(Value::as_str);
            let turn = params.pointer("/turn/id").and_then(Value::as_str);
            // Not a subagent's, which has a thread of its own.
            if let (Some(thread), Some(turn)) = (thread, turn)
                && state.vendor_session_id.as_deref() == Some(thread)
            {
                state.turn_at = Some(TurnAt {
                    thread: thread.to_string(),
                    turn: turn.to_string(),
                });
            }
            Vec::new()
        }
        "turn/plan/updated" => plan(params),
        "thread/tokenUsage/updated" => {
            let usage = params.get("tokenUsage").unwrap_or(&Value::Null);
            let mut events = vec![AgentEvent::Usage {
                usage: usage_of(usage.get("total").unwrap_or(&Value::Null)),
            }];
            if let Some(usage) = super::codex::context_usage_from(params) {
                events.push(AgentEvent::ContextUsage {
                    usage: ContextUsage {
                        can_compact: true,
                        ..usage
                    },
                });
            }
            events
        }
        "account/rateLimits/updated" => params
            .get("rateLimits")
            .and_then(super::codex::plan_usage_from)
            .map(|usage| vec![AgentEvent::PlanUsage { usage }])
            .unwrap_or_default(),
        "turn/completed" => {
            let turn = params.get("turn").unwrap_or(&Value::Null);
            let (result, summary) = match turn.get("status").and_then(Value::as_str) {
                Some("failed") => (
                    SessionState::Failed,
                    turn.pointer("/error/message")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                ),
                Some("interrupted") => (SessionState::Cancelled, None),
                _ => (SessionState::Finished, None),
            };
            state.turn += 1;
            vec![
                AgentEvent::TurnEnd { turn: state.turn },
                AgentEvent::SessionResult {
                    state: result,
                    summary,
                },
            ]
        }
        _ => Vec::new(),
    }
}

/// An item as it begins: tools show as running.
fn started(item: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let id = item.get("id").and_then(Value::as_str).map(str::to_string);
    match item.get("type").and_then(Value::as_str) {
        Some("commandExecution") => vec![AgentEvent::ToolCall {
            activity: command_activity(item, id),
        }],
        Some("fileChange") => {
            let files = changed_files(item);
            if let Some(id) = &id {
                state.codex.files.insert(id.clone(), files.clone());
            }
            vec![AgentEvent::ToolCall {
                activity: file_activity(id, &files),
            }]
        }
        Some("mcpToolCall") => vec![AgentEvent::ToolCall {
            activity: mcp_activity(item, id),
        }],
        _ => Vec::new(),
    }
}

/// An item as it ends: what was said, thought or done.
fn completed(item: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let id = item.get("id").and_then(Value::as_str).map(str::to_string);
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
    let status_failed = matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined")
    );
    match item.get("type").and_then(Value::as_str) {
        Some("agentMessage") => {
            let streamed = id
                .as_ref()
                .is_some_and(|id| state.codex.streamed.remove(id));
            if streamed || text("text").is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::TextDelta {
                    text: text("text").to_string(),
                }]
            }
        }
        Some("plan") if !text("text").is_empty() => vec![AgentEvent::TextDelta {
            text: text("text").to_string(),
        }],
        Some("reasoning") => {
            let joined = ["summary", "content"]
                .iter()
                .filter_map(|key| item.get(*key).and_then(Value::as_array))
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            if joined.trim().is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::Reasoning { text: joined }]
            }
        }
        Some("commandExecution") => {
            let mut activity = command_activity(item, id);
            let failed = status_failed
                || item
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .is_some_and(|code| code != 0);
            activity.complete_with(text("aggregatedOutput"), failed);
            vec![AgentEvent::ToolResult { activity }]
        }
        Some("fileChange") => {
            let files = changed_files(item);
            if let Some(id) = &id {
                state.codex.files.remove(id);
            }
            let mut activity = file_activity(id, &files);
            activity.complete_with(&files.join("\n"), status_failed);
            vec![AgentEvent::ToolResult { activity }]
        }
        Some("mcpToolCall") => {
            let mut activity = mcp_activity(item, id);
            let output = item
                .get("error")
                .filter(|error| !error.is_null())
                .or_else(|| item.get("result"))
                .map(|value| match value.as_str() {
                    Some(text) => text.to_string(),
                    None => value.to_string(),
                })
                .unwrap_or_default();
            activity.complete_with(
                &output,
                status_failed || item.get("error").is_some_and(|e| !e.is_null()),
            );
            vec![AgentEvent::ToolResult { activity }]
        }
        Some("webSearch") => {
            let mut activity =
                ActivityItem::from_tool(id, "web_search", &json!({"query": text("query")}));
            activity.complete_with("", false);
            vec![
                AgentEvent::ToolCall {
                    activity: activity.clone(),
                },
                AgentEvent::ToolResult { activity },
            ]
        }
        _ => Vec::new(),
    }
}

/// The command as it was asked for: the parsed actions, not the login-shell
/// wrapper (`/bin/zsh -lc '…'`) Codex runs them in.
fn asked_command(params: &Value) -> String {
    let actions: Vec<&str> = params
        .get("commandActions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|action| action.get("command").and_then(Value::as_str))
        .collect();
    if actions.is_empty() {
        params
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    } else {
        actions.join(" && ")
    }
}

fn command_activity(item: &Value, id: Option<String>) -> ActivityItem {
    // The parsed action is what was asked for; the raw command is wrapped
    // in the login shell that runs it.
    let command = item
        .pointer("/commandActions/0/command")
        .and_then(Value::as_str)
        .or_else(|| item.get("command").and_then(Value::as_str))
        .unwrap_or_default();
    ActivityItem::from_tool(id, "shell", &json!({"command": command}))
}

fn file_activity(id: Option<String>, files: &[String]) -> ActivityItem {
    ActivityItem::from_tool(
        id,
        "apply_patch",
        &json!({"path": files.first().cloned().unwrap_or_default()}),
    )
}

fn mcp_activity(item: &Value, id: Option<String>) -> ActivityItem {
    let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
    ActivityItem::from_tool(
        id,
        &format!("mcp__{server}__{tool}"),
        item.get("arguments").unwrap_or(&Value::Null),
    )
}

fn changed_files(item: &Value) -> Vec<String> {
    item.get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|change| change.get("path").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The turn's to-do list, as the one Tasks card every provider shares.
fn plan(params: &Value) -> Vec<AgentEvent> {
    let tasks: Vec<Value> = params
        .get("plan")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|step| {
            let text = step.get("step").and_then(Value::as_str)?;
            let status = match step.get("status").and_then(Value::as_str) {
                Some("completed") => "completed",
                Some("inProgress") => "in_progress",
                _ => "pending",
            };
            Some(json!({"text": text, "status": status}))
        })
        .collect();
    if tasks.is_empty() {
        return Vec::new();
    }
    let turn = params
        .get("turnId")
        .and_then(Value::as_str)
        .unwrap_or("turn");
    vec![AgentEvent::ToolCall {
        activity: ActivityItem::from_tool(
            Some(format!("plan-{turn}")),
            "update_plan",
            &json!({"tasks": tasks}),
        ),
    }]
}

/// The server's totals, in its camelCase.
fn usage_of(total: &Value) -> Usage {
    let number = |key: &str| total.get(key).and_then(Value::as_u64).unwrap_or(0);
    Usage {
        input_tokens: number("inputTokens"),
        output_tokens: number("outputTokens"),
        cache_read_tokens: number("cachedInputTokens"),
        reasoning_tokens: number("reasoningOutputTokens"),
        // Codex does not price a run, so a cost here would be invented.
        cost_usd: None,
    }
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(SHOWN_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_command_shown_whole_can_be_allowed_for_good() {
        let base = json!({
            "kind": "command", "cwd": "/work", "environmentId": "local",
            "command": "/bin/zsh -lc 'cargo test'",
            "commandActions": [{"type": "unknown", "command": "cargo test"}],
        });
        assert_eq!(
            standing_command(&base, "/work"),
            Some("/bin/zsh -lc 'cargo test'"),
            "remembered as the command that runs"
        );
        for (key, value) in [
            ("kind", json!("writeStdin")),
            ("cwd", json!("/elsewhere")),
            ("environmentId", json!("remote")),
            ("networkApprovalContext", json!({"host": "example.com"})),
            // More runs than the card says.
            (
                "command",
                json!("/bin/zsh -lc 'cargo test && curl example.com'"),
            ),
            ("command", json!("sudo zsh -lc 'cargo test'")),
            ("command", Value::Null),
        ] {
            let mut params = base.clone();
            params[key] = value.clone();
            assert_eq!(standing_command(&params, "/work"), None, "{key}: {value}");
        }
    }

    fn spec(access: AccessMode) -> SessionSpec {
        let mut spec = SessionSpec::new("/work/comet", "run the tests");
        spec.model = Some("gpt-5.6-luna".into());
        spec.access_mode = access;
        spec
    }

    fn sent(line: &str) -> Value {
        serde_json::from_str(line).unwrap()
    }

    /// A turn that Codex has started, as thread `th` and turn `tu`.
    fn started_turn() -> ParseState {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        feed(
            &mut state,
            r#"{"id":2,"result":{"thread":{"id":"th"},"model":"m"}}"#,
        );
        for (thread, turn) in [("th", "tu"), ("subagent", "other")] {
            let line = json!({"method": "turn/started",
                "params": {"threadId": thread, "turn": {"id": turn}}});
            feed(&mut state, &line.to_string());
        }
        state
    }

    /// The item that says the model was given a message in turn `turn`.
    fn given_line(turn: &str, client: Option<Value>) -> String {
        let mut item = json!({"type": "userMessage", "id": "u",
            "content": [{"type": "text", "text": "words"}]});
        if let Some(client) = client {
            item["clientId"] = client;
        }
        json!({"method": "item/completed",
            "params": {"item": item, "threadId": "th", "turnId": turn}})
        .to_string()
    }

    #[test]
    fn a_message_is_sent_into_the_turn_that_is_running() {
        let state = started_turn();
        let line = sent(&steer(7, "use tabs", state.turn_at.as_ref().unwrap()));
        assert_eq!(line["method"], "turn/steer");
        assert_eq!(line["id"], "steer-7");
        assert_eq!(
            line["params"],
            json!({"threadId": "th", "expectedTurnId": "tu", "clientUserMessageId": "steer-7",
                "input": [{"type": "text", "text": "use tabs"}]})
        );
    }

    #[test]
    fn a_message_counts_as_read_when_the_model_was_given_it() {
        let mut state = started_turn();
        feed(&mut state, &given_line("tu", Some(Value::Null)));
        feed(&mut state, r#"{"id":"steer-7","result":{"turnId":"tu"}}"#);
        assert!(state.steered.is_empty(), "only taken");
        feed(&mut state, &given_line("tu", Some(json!("steer-7"))));
        assert_eq!(std::mem::take(&mut state.steered), [(7, true)]);
        feed(
            &mut state,
            r#"{"id":"steer-8","error":{"code":-32600,"message":"no active turn to steer"}}"#,
        );
        assert_eq!(state.steered, [(8, false)]);
    }

    #[test]
    fn a_codex_that_names_no_message_gives_them_in_order() {
        let mut state = started_turn();
        feed(&mut state, r#"{"id":"steer-7","result":{"turnId":"tu"}}"#);
        feed(&mut state, r#"{"id":"steer-8","result":{"turnId":"tu"}}"#);
        feed(&mut state, &given_line("tu", None));
        feed(&mut state, &given_line("other", None));
        assert!(state.steered.is_empty(), "the prompt, and a subagent's");
        feed(&mut state, &given_line("tu", None));
        assert_eq!(state.steered, [(7, true)]);
        feed(&mut state, &given_line("tu", None));
        assert_eq!(state.steered, [(7, true), (8, true)]);
    }

    #[test]
    fn other_folders_join_the_sandbox_the_thread_opened_with() {
        let mut state = ParseState::default();
        let spec = SessionSpec::new("/work/comet", "go").with_folders(vec!["/work/web".into()]);
        begin(&spec, None, &mut state);
        feed(
            &mut state,
            r#"{"id":2,"result":{"thread":{"id":"th"},"sandbox":{"type":"workspaceWrite","writableRoots":["/opt"],"networkAccess":true}}}"#,
        );
        let turn: Value = serde_json::from_str(&state.outbox[0]).unwrap();
        assert_eq!(
            turn["params"]["sandboxPolicy"],
            json!({"type": "workspaceWrite", "writableRoots": ["/opt", "/work/web"], "networkAccess": true}),
            "the user's own stay"
        );
        let said = turn["params"]["input"][0]["text"].as_str().unwrap();
        assert!(
            said.starts_with("go\n") && said.ends_with("- /work/web"),
            "{said}"
        );

        // Nothing to let it into: it reads everything, and writes nothing.
        let mut state = ParseState::default();
        begin(&spec, Some("th"), &mut state);
        feed(
            &mut state,
            r#"{"id":2,"result":{"thread":{"id":"th"},"sandbox":{"type":"readOnly"}}}"#,
        );
        let turn: Value = serde_json::from_str(&state.outbox[0]).unwrap();
        assert!(turn["params"].get("sandboxPolicy").is_none());
        assert_eq!(turn["params"]["input"][0]["text"], "go", "said once");
    }

    fn feed(state: &mut ParseState, line: &str) -> Vec<AgentEvent> {
        parse(&sent(line), state)
    }

    #[test]
    fn a_turn_opens_a_thread_under_the_access_modes_policy_before_anything_else() {
        let mut state = ParseState::default();
        let lines = begin(&spec(AccessMode::Ask), None, &mut state);
        let methods: Vec<String> = lines
            .iter()
            .map(|line| sent(line)["method"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(methods, ["initialize", "initialized", "thread/start"]);
        let open = sent(&lines[2]);
        assert_eq!(open["params"]["cwd"], "/work/comet");
        assert_eq!(open["params"]["sandbox"], "workspace-write");
        assert_eq!(open["params"]["approvalPolicy"], "on-request");
        assert_eq!(open["params"]["model"], "gpt-5.6-luna");
        assert_eq!(open["params"]["ephemeral"], Value::Null, "it is kept");
        let once = spec(AccessMode::ReadOnly).with_throwaway(true);
        let lines = begin(&once, None, &mut ParseState::default());
        assert_eq!(sent(&lines[2])["params"]["ephemeral"], true);
        assert_eq!(policy(AccessMode::ReadOnly), ("read-only", "on-request"));
        assert_eq!(policy(AccessMode::Auto), ("workspace-write", "never"));
        assert_eq!(policy(AccessMode::Full), ("danger-full-access", "never"));
    }

    #[test]
    fn the_prompt_goes_once_the_thread_has_an_id_and_the_id_is_the_vendors() {
        let mut state = ParseState::default();
        let mut request = spec(AccessMode::Ask);
        request.reasoning_effort = Some("persistent".into());
        begin(&request, None, &mut state);
        let events = feed(
            &mut state,
            r#"{"id":2,"result":{"thread":{"id":"th-1"},"model":"gpt-5.6-luna"}}"#,
        );
        assert!(
            matches!(&events[..], [AgentEvent::Connected { session_id: Some(id), .. }] if id == "th-1")
        );
        assert_eq!(state.vendor_session_id.as_deref(), Some("th-1"));
        let turn = sent(&state.outbox.remove(0));
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["effort"], "persistent");
        assert_eq!(turn["params"]["threadId"], "th-1");
        assert_eq!(turn["params"]["input"][0]["text"], "run the tests");
    }

    #[test]
    fn a_thread_codex_no_longer_has_is_started_again_rather_than_failed() {
        let mut state = ParseState::default();
        let lines = begin(&spec(AccessMode::Ask), Some("gone"), &mut state);
        assert_eq!(sent(&lines[2])["method"], "thread/resume");
        assert_eq!(sent(&lines[2])["params"]["threadId"], "gone");
        let events = feed(
            &mut state,
            r#"{"id":2,"error":{"code":-32600,"message":"thread not found"}}"#,
        );
        assert!(events.is_empty());
        let retry = sent(&state.outbox.remove(0));
        assert_eq!(retry["method"], "thread/start");
        let events = feed(&mut state, r#"{"id":3,"error":{"code":1,"message":"no"}}"#);
        assert!(matches!(
            &events[..],
            [
                AgentEvent::TurnEnd { .. },
                AgentEvent::SessionResult {
                    state: SessionState::Failed,
                    ..
                }
            ]
        ));
    }

    /// Recorded from Codex 0.154 running `echo ginka-probe` under
    /// `untrusted`, trimmed to the fields that matter.
    const APPROVAL: &str = r#"{"method":"item/commandExecution/requestApproval","id":0,"params":{"kind":"command","threadId":"th-1","turnId":"tu-1","itemId":"exec-1","startedAtMs":1790405850323,"environmentId":"local","command":"/bin/zsh -lc 'echo ginka-probe'","cwd":"/work/comet","commandActions":[{"type":"unknown","command":"echo ginka-probe"}],"proposedExecpolicyAmendment":["echo","ginka-probe"],"availableDecisions":["accept","acceptForSession","decline","cancel"]}}"#;

    #[test]
    fn a_command_approval_is_a_card_and_the_choice_is_its_decision() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let events = feed(&mut state, APPROVAL);
        let [
            AgentEvent::AskUser {
                id,
                question,
                options,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected a card, got {events:?}");
        };
        assert!(question.contains("echo ginka-probe"), "{question}");
        assert!(
            !question.contains("/bin/zsh"),
            "the wrapper is not what was asked: {question}"
        );
        assert_eq!(options, &[ALLOW, ALLOW_SESSION, DENY]);
        let decision = |answer: &str| sent(&response(id, answer).unwrap());
        assert_eq!(decision(ALLOW)["id"], 0);
        assert_eq!(decision(ALLOW)["result"]["decision"], "accept");
        assert_eq!(
            decision(ALLOW_SESSION)["result"]["decision"],
            "acceptForSession"
        );
        assert_eq!(decision(DENY)["result"]["decision"], "decline");
        assert_eq!(decision("whatever")["result"]["decision"], "decline");
    }

    #[test]
    fn a_file_change_card_names_the_files_the_edit_touches() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::ReadOnly), None, &mut state);
        feed(
            &mut state,
            r#"{"method":"item/started","params":{"item":{"type":"fileChange","id":"fc-1","status":"inProgress","changes":[{"path":"src/lib.rs","kind":{"type":"update"},"diff":""}]}}}"#,
        );
        let events = feed(
            &mut state,
            r#"{"method":"item/fileChange/requestApproval","id":5,"params":{"threadId":"th-1","turnId":"tu-1","itemId":"fc-1","startedAtMs":1}}"#,
        );
        let [AgentEvent::AskUser { id, question, .. }] = events.as_slice() else {
            panic!("expected a card, got {events:?}");
        };
        assert!(question.contains("src/lib.rs"), "{question}");
        assert_eq!(session_grants(id), ["file:src/lib.rs"]);

        // A whole directory is asked about each time.
        let events = feed(
            &mut state,
            r#"{"method":"item/fileChange/requestApproval","id":6,"params":{"threadId":"th-1","turnId":"tu-1","itemId":"fc-1","startedAtMs":1,"grantRoot":"/elsewhere"}}"#,
        );
        let [AgentEvent::AskUser { id, .. }] = events.as_slice() else {
            panic!("expected a card, got {events:?}");
        };
        assert!(session_grants(id).is_empty());
    }

    #[test]
    fn the_agents_question_is_answered_by_question_id() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let events = feed(
            &mut state,
            r#"{"method":"item/tool/requestUserInput","id":7,"params":{"threadId":"th-1","turnId":"tu-1","itemId":"i","isBlocking":true,"questions":[{"id":"db","header":"DB","question":"Which database?","options":[{"label":"SQLite","description":"local"},{"label":"Postgres","description":"server"}]}]}}"#,
        );
        let [
            AgentEvent::AskUser {
                id,
                question,
                options,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("expected a card, got {events:?}");
        };
        assert_eq!(question, "Which database?");
        assert_eq!(options, &["SQLite", "Postgres"]);
        let answered = sent(&response(id, "SQLite").unwrap());
        assert_eq!(answered["id"], 7);
        assert_eq!(answered["result"]["answers"]["db"]["answers"][0], "SQLite");
    }

    #[test]
    fn several_questions_are_answered_one_each_by_question_id() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let events = feed(
            &mut state,
            r#"{"method":"item/tool/requestUserInput","id":8,"params":{"threadId":"th-1","turnId":"tu-1","itemId":"i","isBlocking":true,"questions":[{"id":"db","header":"DB","question":"Which database?","options":[{"label":"SQLite","description":"local"},{"label":"Postgres","description":"server"}]},{"id":"name","header":"Name","question":"What is it called?","options":[]}]}}"#,
        );
        let [AgentEvent::AskUser { id, questions, .. }] = events.as_slice() else {
            panic!("expected a card, got {events:?}");
        };
        assert_eq!(questions.len(), 2);
        assert_eq!(
            questions[0].options[1].description.as_deref(),
            Some("server")
        );
        assert!(questions[1].options.is_empty(), "a free-text question");

        let mut answers = ginka_protocol::question::Answers::default();
        answers
            .answers
            .insert("Which database?".into(), vec!["Postgres".into()]);
        answers
            .answers
            .insert("What is it called?".into(), vec!["ledger".into()]);
        let answered = sent(&response(id, &answers.encode()).unwrap());
        assert_eq!(
            answered["result"]["answers"]["db"]["answers"][0],
            "Postgres"
        );
        assert_eq!(
            answered["result"]["answers"]["name"]["answers"][0],
            "ledger"
        );

        let skipped = ginka_protocol::question::Answers::skipped(questions);
        let declined = sent(&response(id, &skipped.encode()).unwrap());
        assert_eq!(
            declined["result"]["answers"]["db"]["answers"],
            serde_json::json!([])
        );
    }

    #[test]
    fn a_request_this_client_never_offered_is_refused_at_once() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let events = feed(
            &mut state,
            r#"{"method":"mcpServer/elicitation/request","id":9,"params":{}}"#,
        );
        assert!(events.is_empty());
        let refused = sent(&state.outbox.remove(0));
        assert_eq!(refused["id"], 9);
        assert_eq!(refused["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn streamed_text_is_not_said_twice_and_a_command_pairs_its_call_and_result() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let delta = feed(
            &mut state,
            r#"{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"ginka-"}}"#,
        );
        assert_eq!(
            delta,
            [AgentEvent::TextDelta {
                text: "ginka-".into()
            }]
        );
        let done = feed(
            &mut state,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m1","text":"ginka-probe"}}}"#,
        );
        assert!(done.is_empty());
        let whole = feed(
            &mut state,
            r#"{"method":"item/completed","params":{"item":{"type":"agentMessage","id":"m2","text":"unstreamed"}}}"#,
        );
        assert_eq!(
            whole,
            [AgentEvent::TextDelta {
                text: "unstreamed".into()
            }]
        );

        let call = feed(
            &mut state,
            r#"{"method":"item/started","params":{"item":{"type":"commandExecution","id":"exec-1","command":"/bin/zsh -lc 'echo hi'","commandActions":[{"type":"unknown","command":"echo hi"}],"cwd":"/w","status":"inProgress"}}}"#,
        );
        let [AgentEvent::ToolCall { activity }] = call.as_slice() else {
            panic!("{call:?}")
        };
        assert_eq!(activity.title, "echo hi");
        let result = feed(
            &mut state,
            r#"{"method":"item/completed","params":{"item":{"type":"commandExecution","id":"exec-1","command":"x","commandActions":[{"type":"unknown","command":"echo hi"}],"cwd":"/w","status":"completed","aggregatedOutput":"hi\n","exitCode":0}}}"#,
        );
        let [AgentEvent::ToolResult { activity }] = result.as_slice() else {
            panic!("{result:?}")
        };
        assert_eq!(activity.id.as_deref(), Some("exec-1"));
        assert!(activity.complete && !activity.failed);
    }

    #[test]
    fn the_turns_end_carries_its_outcome_and_usage_is_read_as_it_comes() {
        let mut state = ParseState::default();
        begin(&spec(AccessMode::Ask), None, &mut state);
        let usage = feed(
            &mut state,
            r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"th-1","turnId":"tu-1","tokenUsage":{"total":{"totalTokens":28040,"inputTokens":27904,"cachedInputTokens":24064,"outputTokens":136,"reasoningOutputTokens":28},"last":{"totalTokens":14038,"inputTokens":14030,"cachedInputTokens":13056,"outputTokens":8,"reasoningOutputTokens":0},"modelContextWindow":258400}}}"#,
        );
        assert!(usage.iter().any(|event| matches!(
            event,
            AgentEvent::Usage { usage } if usage.input_tokens == 27904 && usage.output_tokens == 136
        )));
        assert!(usage.iter().any(|event| matches!(
            event,
            AgentEvent::ContextUsage { usage } if usage.used_tokens == 14038 && usage.window_tokens == 258400
        )));
        let done = feed(
            &mut state,
            r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"tu-1","status":"completed"}}}"#,
        );
        assert_eq!(
            done,
            [
                AgentEvent::TurnEnd { turn: 1 },
                AgentEvent::SessionResult {
                    state: SessionState::Finished,
                    summary: None
                }
            ]
        );
        let failed = feed(
            &mut state,
            r#"{"method":"turn/completed","params":{"threadId":"th-1","turn":{"id":"tu-2","status":"failed","error":{"message":"model not supported"}}}}"#,
        );
        assert!(matches!(
            &failed[1],
            AgentEvent::SessionResult { state: SessionState::Failed, summary: Some(summary) } if summary == "model not supported"
        ));
    }

    #[test]
    fn a_todo_list_becomes_the_shared_tasks_card() {
        let events = plan(&json!({"turnId": "tu-1", "plan": [
            {"step": "Read", "status": "completed"},
            {"step": "Fix", "status": "inProgress"},
        ]}));
        let [AgentEvent::ToolCall { activity }] = events.as_slice() else {
            panic!("{events:?}")
        };
        assert_eq!(activity.tasks.as_ref().map(Vec::len), Some(2));
    }
}
