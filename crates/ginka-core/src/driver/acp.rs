//! The Agent Client Protocol driver.
//!
//! ACP is JSON-RPC 2.0 over the agent's stdio, and one adapter covers every
//! agent that speaks it (`docs/roadmap.md` §4.2); [`AcpDriver::all`] lists the
//! ones this build names. Unlike the `claude` and `codex` streams it is a
//! conversation rather than a report — the prompt can only be sent once the
//! agent has answered `session/new` with an id — so the driver keeps its half
//! of the exchange in [`AcpState`] and hands the supervisor what to write
//! next through [`ParseState::outbox`].
//!
//! A turn is one process, as with every driver: `initialize`, then
//! `session/new` (or `session/load` for a conversation the agent can reload),
//! then one `session/prompt`, whose answer ends the turn. The agent's replay
//! of a loaded conversation is not recorded again.
//!
//! The model and reasoning level are options of the open conversation: the
//! agent's answer lists what it offers, and what the session asks for is set
//! there before the prompt. It holds for that conversation and leaves the
//! CLI's own configuration alone.

use super::{
    ActivityItem, ActivityKind, AgentDriver, CommandSpec, ModelCatalogueProbe, ParseState,
    SeenModels, SessionSpec,
};
use crate::account::share::{SharedRest, SharedState};
use crate::tools::McpTransport;
use ginka_protocol::AgentEvent;
use ginka_protocol::event::{TaskItem, TaskStatus, Usage};
use ginka_protocol::ids::intern;
use ginka_protocol::model::SessionState;
use ginka_protocol::provider::{
    AccessMode, OptionOutcome, ProviderModel, ProviderOption, SessionOptions,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The ACP version this driver speaks.
pub(crate) const PROTOCOL_VERSION: u64 = 1;

/// JSON-RPC's "method not found", for requests this client does not serve.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;

/// ACP's "authentication required".
const AUTH_REQUIRED: i64 = -32000;

/// The program of Ginka's own agent (`crates/ginka-agent`).
pub const BUILT_IN: &str = "ginka-agent";

/// One agent reached over ACP.
#[derive(Debug, Clone)]
pub struct AcpDriver {
    id: &'static str,
    display_name: &'static str,
    program: String,
    /// What puts the CLI into ACP mode.
    args: Vec<String>,
    /// What the reader runs to sign in, said when the agent is signed out.
    login: &'static str,
    /// Whether it sets a model it does not list rather than refusing it.
    takes_unlisted_models: bool,
    /// The flag that lets it into another folder, for one that does not take
    /// them over the protocol.
    folder_flag: Option<&'static str>,
    env: Vec<(String, String)>,
    /// The release, for one Ginka installed from the ACP registry.
    release: Option<String>,
    /// Whether a conversation can be picked up again by its id.
    remembers: bool,
}

impl AcpDriver {
    /// Gemini CLI, which serves ACP behind a flag.
    pub fn gemini() -> Self {
        Self {
            takes_unlisted_models: true,
            folder_flag: Some("--include-directories"),
            ..Self::new("gemini", "Gemini", &["--experimental-acp"], "gemini")
        }
    }

    /// OpenCode, which serves ACP as a subcommand.
    pub fn opencode() -> Self {
        Self::new("opencode", "OpenCode", &["acp"], "opencode auth login")
    }

    /// GitHub Copilot CLI.
    pub fn copilot() -> Self {
        Self {
            folder_flag: Some("--add-dir"),
            ..Self::new("copilot", "GitHub Copilot", &["--acp"], "copilot login")
        }
    }

    /// Grok Build. A shared leader process, which its settings can ask for,
    /// would outlive the turn and keep another session's approvals.
    pub fn grok() -> Self {
        Self::new(
            "grok",
            "Grok",
            &["agent", "--no-leader", "stdio"],
            "grok login",
        )
    }

    /// Kimi Code.
    pub fn kimi() -> Self {
        Self::new("kimi", "Kimi Code", &["acp"], "kimi login")
    }

    /// Qwen Code. Its own default has a model decide what runs unasked, so
    /// the mode that asks is named.
    pub fn qwen() -> Self {
        Self {
            folder_flag: Some("--include-directories"),
            ..Self::new(
                "qwen",
                "Qwen Code",
                &["--acp", "--approval-mode", "default"],
                "qwen",
            )
        }
    }

    /// Ginka's own agent, which ships beside the daemon and is found there
    /// first: what is on `PATH` can be another version's.
    pub fn built_in() -> Self {
        let beside = std::env::current_exe().ok().and_then(|exe| {
            let program = exe
                .parent()?
                .join(format!("{BUILT_IN}{}", std::env::consts::EXE_SUFFIX));
            program.is_file().then(|| program.display().to_string())
        });
        Self {
            program: beside.unwrap_or_else(|| BUILT_IN.to_string()),
            takes_unlisted_models: true,
            ..Self::new("ginka", "Ginka", &["acp"], "ginka account api-key ginka")
        }
    }

    /// An agent installed from the ACP registry (`crate::acp_registry`). Ginka
    /// knows of it only what the protocol says.
    pub fn from_registry(id: &str, agent: &crate::settings::AcpAgentSettings) -> Self {
        let id = intern(id);
        Self {
            display_name: intern(&agent.name),
            program: agent.program.clone(),
            args: agent.args.clone(),
            env: agent
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            release: Some(agent.version.clone()),
            remembers: agent.remembers,
            ..Self::new(id, id, &[], intern(&format!("ginka agents login {id}")))
        }
    }

    /// Whether this is the agent Ginka ships, and so one whose every detail
    /// is known here.
    fn is_built_in(&self) -> bool {
        self.id == "ginka"
    }

    /// Every agent this build reaches over ACP, in the order they are offered.
    pub fn all() -> [Self; 7] {
        [
            Self::gemini(),
            Self::opencode(),
            Self::copilot(),
            Self::grok(),
            Self::kimi(),
            Self::qwen(),
            Self::built_in(),
        ]
    }

    /// An agent whose program is called what its id is.
    fn new(
        id: &'static str,
        display_name: &'static str,
        args: &[&str],
        login: &'static str,
    ) -> Self {
        Self {
            id,
            display_name,
            program: id.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            login,
            takes_unlisted_models: false,
            folder_flag: None,
            env: Vec::new(),
            release: None,
            remembers: true,
        }
    }

    /// Run `program` instead of the default binary.
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    /// Set an environment variable for every process this driver starts.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// A prompt as ACP's content blocks: the words, and a link to each attachment.
fn blocks(text: &str, attached: &[std::path::PathBuf]) -> Value {
    let links = attached.iter().filter_map(|file| {
        let uri = url::Url::from_file_path(file).ok()?;
        let name = file.file_name()?.to_string_lossy();
        Some(json!({"type": "resource_link", "uri": uri.as_str(), "name": name}))
    });
    std::iter::once(json!({"type": "text", "text": text}))
        .chain(links)
        .collect()
}

/// This driver's half of one turn's exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpState {
    /// What the agent is called, for what is said about it.
    name: &'static str,
    /// What the reader runs to sign in, for when the agent is signed out.
    login: &'static str,
    /// What `session/prompt` sends, once there is a session to send it to.
    prompt: String,
    cwd: String,
    /// The project's other folders, for an agent that takes them.
    folders: Vec<std::path::PathBuf>,
    takes_folders: bool,
    /// The `mcpServers` array, already in ACP's shape.
    mcp_servers: String,
    /// Whether the agent takes MCP servers over HTTP.
    takes_http: bool,
    /// The conversation to reload, when this turn continues one.
    resume: Option<String>,
    /// Answer permission requests without asking: the session was started in
    /// [`AccessMode::Auto`] or [`AccessMode::Full`].
    auto_approve: bool,
    /// The model to run on, until the agent has been told.
    model: Option<String>,
    /// The attachments the prompt mentions, for the built-in agent. Every
    /// other one opens the path it is given by itself.
    attached: Vec<std::path::PathBuf>,
    /// The built-in agent: a command is shown exactly as it will run, and
    /// what a conversation used is counted over the whole of it.
    built_in: bool,
    /// The user added that model, so it need not be listed.
    model_added: bool,
    /// The reasoning level to run at, until the agent has been told.
    effort: Option<String>,
    /// Nobody goes back to this conversation ([`SessionSpec::throwaway`]).
    throwaway: bool,
    /// What the open conversation offers.
    offer: Offer,
    /// The request that sets one of them, and the model it set where the
    /// answer will not say.
    choosing: Option<(u64, Option<String>)>,
    /// Only look at what is offered: the conversation is never prompted.
    browsing: bool,
    /// Whether the agent deletes a conversation when told to.
    can_delete: bool,
    next_id: u64,
    initialize: Option<u64>,
    open: Option<u64>,
    /// Whether [`AcpState::open`] reopens a conversation, which falls back to a
    /// new session when the agent refuses it.
    loading: bool,
    prompt_id: Option<u64>,
    /// Set while a loaded conversation is replayed: those updates are
    /// already in the transcript.
    replaying: bool,
    /// Tool calls by id, so an update finds its kind and title.
    tools: BTreeMap<String, (ActivityKind, String)>,
}

/// The models an open conversation can run on, and how to choose among them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Offer {
    models: Vec<ProviderModel>,
    model: Option<String>,
    /// The option that chooses the model. An agent that lists models without
    /// one takes `session/set_model`.
    model_option: Option<String>,
    efforts: Vec<ProviderOption>,
    effort: Option<String>,
    effort_option: Option<String>,
}

impl Offer {
    /// Read what an answer or an update offers; `None` where it says nothing
    /// about models.
    fn read(value: &Value) -> Option<Self> {
        let listed = value
            .pointer("/models/availableModels")
            .and_then(Value::as_array);
        let listed = listed.map(Vec::as_slice).unwrap_or_default();
        let mut offer = Self::default();
        if let Some(option) = select(value, "model") {
            offer.model_option = text(option, "id");
            offer.model = text(option, "currentValue");
            offer.models = choices(option)
                .map(|choice| ProviderModel::new(choice.id, choice.label))
                .collect();
        } else {
            offer.model = value
                .pointer("/models/currentModelId")
                .and_then(Value::as_str)
                .map(str::to_string);
            offer.models = listed
                .iter()
                .filter_map(|model| {
                    let id = text(model, "modelId")?;
                    let label = text(model, "name").unwrap_or_else(|| id.clone());
                    Some(ProviderModel::new(id, label))
                })
                .collect();
        }
        if offer.models.is_empty() {
            return None;
        }
        // Grok says every model's levels here, and the current one's below.
        for model in &mut offer.models {
            model.reasoning_efforts = listed
                .iter()
                .find(|entry| text(entry, "modelId").as_ref() == Some(&model.id))
                .and_then(|entry| entry.pointer("/_meta/reasoningEfforts")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(|effort| {
                    let id = text(effort, "value")?;
                    let label = text(effort, "label").unwrap_or_else(|| id.clone());
                    Some(ProviderOption::new(id, label))
                })
                .collect();
        }
        if let Some(option) = select(value, "thought_level") {
            offer.effort_option = text(option, "id");
            offer.effort = text(option, "currentValue");
            offer.efforts = choices(option).collect();
            if let Some(model) = offer
                .models
                .iter_mut()
                .find(|model| Some(&model.id) == offer.model.as_ref())
            {
                model.reasoning_efforts = offer.efforts.clone();
            }
        }
        Some(offer)
    }

    /// What is worth keeping of it. `untouched` says the agent chose the
    /// current model itself, which makes it the default.
    fn seen(&self, untouched: bool) -> SeenModels {
        let mut models = self.models.clone();
        for model in &mut models {
            model.is_default = untouched && Some(&model.id) == self.model.as_ref();
        }
        SeenModels {
            models,
            current: self.model.clone(),
        }
    }
}

/// The choice between values that a conversation offers for `category`.
fn select<'a>(value: &'a Value, category: &str) -> Option<&'a Value> {
    value
        .get("configOptions")?
        .as_array()?
        .iter()
        .find(|option| {
            option.get("category").and_then(Value::as_str) == Some(category)
                && option.get("type").and_then(Value::as_str) == Some("select")
        })
}

/// An option's values, out of the groups an agent may put them in.
fn choices(option: &Value) -> impl Iterator<Item = ProviderOption> + '_ {
    option
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(
            |entry| match entry.get("options").and_then(Value::as_array) {
                Some(group) => group.iter().collect::<Vec<_>>(),
                None => vec![entry],
            },
        )
        .filter_map(|choice| {
            let id = text(choice, "value")?;
            let label = text(choice, "name").unwrap_or_else(|| id.clone());
            Some(ProviderOption::new(id, label))
        })
}

/// A field that says something.
fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

impl AcpState {
    fn request(&mut self, method: &str, params: Value) -> (u64, String) {
        self.next_id += 1;
        let id = self.next_id;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        (id, line.to_string())
    }

    /// The servers this agent can be handed. One over HTTP is only for an
    /// agent that said it takes them: another refuses the conversation.
    fn mcp_servers(&self) -> Value {
        let mut servers: Vec<Value> = serde_json::from_str(&self.mcp_servers).unwrap_or_default();
        servers.retain(|server| {
            let handed = self.takes_http || server["type"] != "http";
            if !handed {
                tracing::warn!(agent = self.name, server = %server["name"],
                    "this agent takes no MCP servers over HTTP");
            }
            handed
        });
        Value::Array(servers)
    }

    /// `params` with where the conversation takes place and what it has there.
    fn placed(&self, mut params: Value) -> Value {
        params["cwd"] = json!(self.cwd);
        params["mcpServers"] = self.mcp_servers();
        if self.takes_folders && !self.folders.is_empty() {
            params["additionalDirectories"] = json!(self.folders);
        }
        params
    }

    /// Open the conversation: reload it when the agent can, start one when
    /// it cannot.
    fn open(&mut self, reopen: Option<&str>, state: &mut ParseState) {
        let (id, line) = match self.resume.clone().zip(reopen) {
            Some((session, method)) => {
                self.loading = true;
                self.replaying = true;
                state.vendor_session_id = Some(session.clone());
                self.request(method, self.placed(json!({"sessionId": session})))
            }
            None => {
                self.loading = false;
                self.request("session/new", self.placed(json!({})))
            }
        };
        self.open = Some(id);
        state.outbox.push(line);
    }

    /// Set what the session asks for that the conversation is not already
    /// at, one answer at a time, and send the prompt once it is. What the
    /// agent does not offer fails the turn: running on something else
    /// unasked would be worse, and not every agent refuses it itself.
    fn proceed(&mut self, session: &str, state: &mut ParseState) -> Result<(), String> {
        // A throwaway question names a kind of model rather than one: the
        // agent's own of that kind answers it, or else whatever it is on.
        if self.throwaway
            && let Some(kind) = self.model.take()
        {
            let offered = &self.offer.models;
            self.model = offered
                .iter()
                .find(|offered| offered.id == kind)
                .or_else(|| offered.iter().find(|offered| offered.id.contains(&kind)))
                .map(|offered| offered.id.clone());
        }
        if let Some(model) = self.model.take()
            && self.offer.model.as_ref() != Some(&model)
        {
            let listed = self.offer.models.iter().any(|offered| offered.id == model);
            if !listed && !self.model_added {
                return Err(format!("{} does not offer the model {model}", self.name));
            }
            let (id, line) = match self.offer.model_option.clone() {
                Some(option) => self.set_option(session, &option, &model),
                None => self.request(
                    "session/set_model",
                    json!({"sessionId": session, "modelId": model}),
                ),
            };
            self.choosing = Some((id, Some(model)));
            state.outbox.push(line);
            return Ok(());
        }
        if let Some(effort) = self.effort.take()
            && self.offer.effort.as_ref() != Some(&effort)
        {
            let option = self.offer.effort_option.clone().filter(|_| {
                self.offer
                    .efforts
                    .iter()
                    .any(|offered| offered.id == effort)
            });
            let Some(option) = option else {
                return Err(format!(
                    "{} does not offer the reasoning effort {effort} for this model",
                    self.name
                ));
            };
            let (id, line) = self.set_option(session, &option, &effort);
            self.choosing = Some((id, None));
            state.outbox.push(line);
            return Ok(());
        }
        self.send_prompt(session, state);
        Ok(())
    }

    fn set_option(&mut self, session: &str, option: &str, value: &str) -> (u64, String) {
        self.request(
            "session/set_config_option",
            json!({"sessionId": session, "configId": option, "value": value}),
        )
    }

    fn send_prompt(&mut self, session: &str, state: &mut ParseState) {
        let blocks = blocks(&self.prompt, &self.attached);
        let (id, line) = self.request(
            "session/prompt",
            json!({"sessionId": session, "prompt": blocks}),
        );
        self.prompt_id = Some(id);
        state.outbox.push(line);
    }
}

impl AgentDriver for AcpDriver {
    /// OpenCode's sign-in asks at a terminal. Its local server takes the same
    /// thing in one request, and puts it beside the other providers' keys.
    /// Its key can be in the system's keychain.
    fn logout_command(&self) -> Option<CommandSpec> {
        self.is_built_in()
            .then(|| CommandSpec::new(&self.program).arg("logout"))
    }

    fn key_handover(&self) -> Option<crate::account::key::KeyHandover> {
        if self.is_built_in() {
            return Some(crate::account::key::KeyHandover::Stdin(
                CommandSpec::new(&self.program)
                    .arg("login")
                    .arg("--with-api-key"),
            ));
        }
        (self.id == "opencode").then(|| {
            let mut command = CommandSpec::new(&self.program)
                .arg("serve")
                .arg("--hostname")
                .arg("127.0.0.1")
                .arg("--port")
                .arg("0");
            command.env.extend(self.env.iter().cloned());
            crate::account::key::KeyHandover::Server(crate::account::key::KeyServer {
                command,
                user: "opencode",
                password_variable: "OPENCODE_SERVER_PASSWORD",
                path: "/auth/openai",
                body: |key| json!({"type": "api", "key": key}),
            })
        })
    }

    fn id(&self) -> &'static str {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    /// The built-in agent keeps each login in a directory of its own. None of
    /// the others is known to read one from its environment.
    fn home_variable(&self) -> Option<&'static str> {
        self.is_built_in().then_some("GINKA_AGENT_HOME")
    }

    fn shared_state(&self) -> Option<SharedState> {
        self.is_built_in().then_some(SharedState {
            default_dir: ".ginka/agent",
            threads: "sessions",
            companions: &[],
            locks: &[],
            rest: SharedRest::Only(&[]),
            database_variable: None,
        })
    }

    fn auth_command(&self) -> Option<CommandSpec> {
        self.is_built_in()
            .then(|| CommandSpec::new(&self.program).arg("status"))
    }

    fn parse_auth(&self, output: &str) -> Option<(bool, Option<String>)> {
        match output.trim() {
            "Not signed in" => Some((false, None)),
            said if said.starts_with("Signed in") => Some((true, Some(said.to_string()))),
            _ => None,
        }
    }

    /// The exact command, which the card shows whole, or one of Ginka's own
    /// tools, as with every agent.
    fn standing_request(&self, request_id: &str) -> Option<crate::approval::Subject> {
        let asked: Value = serde_json::from_str(request_id).ok()?;
        if let Some(tool) = asked["tool"].as_str() {
            return crate::approval::Subject::own_tool(tool, asked.get("host"));
        }
        crate::approval::Subject::command(asked["standing"].as_str()?)
    }

    /// None until a conversation has been opened: the list is the account's.
    fn models(&self) -> Vec<ProviderModel> {
        Vec::new()
    }

    fn takes_unlisted_models(&self) -> bool {
        self.takes_unlisted_models
    }

    fn learns_models(&self) -> bool {
        true
    }

    fn browse_models(
        &self,
        cwd: &std::path::Path,
        state: &mut ParseState,
    ) -> Option<ModelCatalogueProbe> {
        let spec = SessionSpec::new(cwd, "");
        let input = self.begin(&spec, None, state);
        state.acp.browsing = true;
        Some(ModelCatalogueProbe {
            command: self.start_command(&spec),
            input,
        })
    }

    /// A conversation is told its model and level every turn, and keeps them
    /// until told otherwise. Going back to the agent's own choice is the one
    /// thing that cannot be said to it.
    fn apply_options(&self, before: &SessionOptions, after: &SessionOptions) -> OptionOutcome {
        let model_dropped = before.model.is_some() && after.model.is_none();
        let effort_dropped = before.model == after.model
            && before.reasoning_effort.is_some()
            && after.reasoning_effort.is_none();
        if model_dropped || effort_dropped {
            OptionOutcome::RestartRequired
        } else {
            OptionOutcome::Absorbed
        }
    }

    fn program(&self) -> &str {
        &self.program
    }

    fn probe_command(&self) -> CommandSpec {
        CommandSpec::new(&self.program).arg("--version")
    }

    fn release(&self) -> Option<&str> {
        self.release.as_deref()
    }

    fn remembers(&self) -> bool {
        self.remembers
    }

    /// The first word that is a number: `0.9.1`, `v1.2.3`, `opencode 0.4.2`,
    /// or the end of a sentence.
    fn parse_version(&self, output: &str) -> Option<String> {
        output
            .split_whitespace()
            .map(|word| word.trim_start_matches('v').trim_end_matches('.'))
            .find(|word| word.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .map(str::to_string)
    }

    fn start_command(&self, spec: &SessionSpec) -> CommandSpec {
        let mut command = CommandSpec::new(&self.program).args(self.args.iter().cloned());
        if self.is_built_in() {
            command = command.arg("--access").arg(spec.access_mode.as_str());
        }
        if let Some(flag) = self.folder_flag {
            for folder in &spec.folders {
                command = command.arg(flag).arg(folder.display().to_string());
            }
        }
        for (key, value) in self.env.iter().chain(spec.env.iter()) {
            command = command.env(key, value);
        }
        command
    }

    /// The same process: which conversation to continue is said over the
    /// protocol, in [`AgentDriver::begin`].
    fn resume_command(&self, spec: &SessionSpec, _vendor_session_id: &str) -> CommandSpec {
        self.start_command(spec)
    }

    fn begin(
        &self,
        spec: &SessionSpec,
        vendor_session_id: Option<&str>,
        state: &mut ParseState,
    ) -> Vec<String> {
        let servers: Vec<Value> = spec
            .mcp_servers
            .iter()
            .map(|server| {
                let named = |entries: &[(String, String)]| -> Value {
                    entries
                        .iter()
                        .map(|(name, value)| json!({"name": name, "value": value}))
                        .collect()
                };
                match &server.transport {
                    McpTransport::Stdio { command, args, env } => json!({
                        "name": server.name, "command": command, "args": args, "env": named(env),
                    }),
                    McpTransport::Http { url, headers } => json!({
                        "type": "http", "name": server.name, "url": url, "headers": named(headers),
                    }),
                }
            })
            .collect();
        let acp = &mut state.acp;
        acp.name = self.display_name;
        acp.login = self.login;
        acp.model = spec.model.clone();
        acp.built_in = self.is_built_in();
        acp.model_added = spec.model_added;
        acp.effort = spec.reasoning_effort.clone();
        acp.throwaway = spec.throwaway;
        acp.prompt = match vendor_session_id {
            Some(_) => spec.agent_prompt(),
            None => spec.prompt_naming_folders(),
        };
        acp.folders = spec.folders.clone();
        acp.attached = spec
            .attachments
            .as_ref()
            .filter(|_| self.is_built_in())
            .map(|root| crate::attachment::mentioned(&acp.prompt, root))
            .unwrap_or_default();
        acp.cwd = spec.workspace_path.display().to_string();
        acp.mcp_servers = Value::Array(servers).to_string();
        acp.resume = vendor_session_id.map(str::to_string);
        acp.auto_approve = matches!(spec.access_mode, AccessMode::Auto | AccessMode::Full);
        let (id, line) = acp.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                // Files and terminals stay the agent's own: Ginka has no
                // editor buffer to offer, and the worktree is on the same disk.
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                },
            }),
        );
        acp.initialize = Some(id);
        vec![line]
    }

    fn supports_responses(&self) -> bool {
        true
    }

    fn confirms_steer(&self) -> bool {
        self.is_built_in()
    }

    /// ACP has no message for a turn that is running, so this is one of
    /// ours, which only the built-in agent knows. It leaves out the
    /// conversation: a process is given one turn, and the message can be
    /// sent before its conversation is open.
    fn encode_steer(
        &self,
        id: u64,
        text: &str,
        attachments: Option<&std::path::Path>,
        _at: Option<&super::TurnAt>,
    ) -> Option<String> {
        if !self.is_built_in() {
            return None;
        }
        let attached = attachments
            .map(|root| crate::attachment::mentioned(text, root))
            .unwrap_or_default();
        Some(
            json!({
                "jsonrpc": "2.0",
                "id": super::steer_id(id),
                "method": "_ginka/steer",
                "params": {"prompt": blocks(text, &attached)},
            })
            .to_string(),
        )
    }

    /// `request_id` is the one [`permission_request`] made: the JSON-RPC id
    /// and the options offered, so the answer can name the option chosen.
    fn encode_response(&self, request_id: &str, response: &str) -> Option<String> {
        let asked: Value = serde_json::from_str(request_id).ok()?;
        let chosen = asked
            .get("options")?
            .as_array()?
            .iter()
            .filter_map(Value::as_array)
            .find(|pair| pair.first().and_then(Value::as_str) == Some(response.trim()))
            .and_then(|pair| pair.get(1))
            .and_then(Value::as_str);
        let outcome = match chosen {
            Some(option) => json!({"outcome": "selected", "optionId": option}),
            // Anything that is not one of the offered choices declines.
            None => json!({"outcome": "cancelled"}),
        };
        Some(
            json!({"jsonrpc": "2.0", "id": asked.get("rpc")?, "result": {"outcome": outcome}})
                .to_string(),
        )
    }

    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<AgentEvent> {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            state.unrecognized += 1;
            return Vec::new();
        };
        if value.get("jsonrpc").is_none() {
            state.unrecognized += 1;
            return Vec::new();
        }
        state.recognized += 1;
        let method = value.get("method").and_then(Value::as_str);
        let id = value.get("id").filter(|id| !id.is_null());
        match (method, id) {
            (None, Some(id)) => {
                if let Some(message) = super::steered_id(id) {
                    let given = value.get("result").is_some();
                    state.steered.push((message, given));
                    return Vec::new();
                }
                answer(id.as_u64(), &value, state)
            }
            (Some("session/request_permission"), Some(id)) => {
                permission_request(id, &value["params"], state)
            }
            (Some(_), Some(id)) => {
                // Nothing else was offered in `clientCapabilities`; say so
                // rather than leave the agent waiting.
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
            (Some("session/update"), None) if !state.acp.replaying => {
                update(&value["params"]["update"], state)
            }
            _ => Vec::new(),
        }
    }
}

/// An answer to one of this driver's requests.
fn answer(id: Option<u64>, value: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let error = value
        .get("error")
        .map(|error| error_text(error, state.acp.login));
    let result = value.get("result").cloned().unwrap_or(Value::Null);
    let asked = |mine: Option<u64>| id.is_some() && id == mine;
    if asked(state.acp.initialize) {
        if let Some(error) = error {
            return failed(error);
        }
        // Loading also replays the conversation, which is not needed: an
        // agent that only resumes one leaves that out.
        let reopen = if result.pointer("/agentCapabilities/loadSession") == Some(&json!(true)) {
            Some("session/load")
        } else {
            result
                .pointer("/agentCapabilities/sessionCapabilities/resume")
                .is_some_and(Value::is_object)
                .then_some("session/resume")
        };
        state.acp.takes_http =
            result.pointer("/agentCapabilities/mcpCapabilities/http") == Some(&json!(true));
        state.acp.can_delete = result
            .pointer("/agentCapabilities/sessionCapabilities/delete")
            .is_some_and(|delete| !delete.is_null());
        state.acp.takes_folders = result
            .pointer("/agentCapabilities/sessionCapabilities/additionalDirectories")
            .is_some_and(|taken| !taken.is_null());
        let mut acp = std::mem::take(&mut state.acp);
        acp.open(reopen, state);
        state.acp = acp;
        return Vec::new();
    }
    if asked(state.acp.open) {
        state.acp.replaying = false;
        if let Some(error) = error {
            if !state.acp.loading {
                return failed(error);
            }
            // A conversation the agent no longer has: start again with what
            // the prompt says rather than fail the turn.
            let mut acp = std::mem::take(&mut state.acp);
            acp.resume = None;
            state.vendor_session_id = None;
            acp.open(None, state);
            state.acp = acp;
            return Vec::new();
        }
        let session = if state.acp.loading {
            state.vendor_session_id.clone()
        } else {
            result
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        let Some(session) = session else {
            return failed("the agent opened no session".to_string());
        };
        state.vendor_session_id = Some(session.clone());
        let untouched = !state.acp.loading;
        offered(&result, untouched, state);
        let mut acp = std::mem::take(&mut state.acp);
        if acp.browsing {
            if acp.can_delete {
                let (_, line) = acp.request("session/delete", json!({"sessionId": session}));
                state.outbox.push(line);
            }
            state.acp = acp;
            // An agent that offers no choice has said so.
            state.seen_models.get_or_insert_default();
            return Vec::new();
        }
        // The others leave the model to what was asked for.
        let model = acp
            .built_in
            .then(|| acp.model.clone().or_else(|| acp.offer.model.clone()))
            .flatten();
        let proceeded = acp.proceed(&session, state);
        state.acp = acp;
        let mut events = vec![AgentEvent::Connected {
            session_id: Some(session),
            model,
        }];
        if let Err(reason) = proceeded {
            events.extend(failed(reason));
        }
        return events;
    }
    if let Some((_, chosen)) = state.acp.choosing.take_if(|(mine, _)| asked(Some(*mine))) {
        if let Some(error) = error {
            return failed(error);
        }
        if let Some(model) = chosen {
            // What belonged to the model before is not this one's.
            state.acp.offer.model = Some(model);
            state.acp.offer.effort = None;
            state.acp.offer.effort_option = None;
        }
        offered(&result, false, state);
        let session = state.vendor_session_id.clone().unwrap_or_default();
        let mut acp = std::mem::take(&mut state.acp);
        let proceeded = acp.proceed(&session, state);
        state.acp = acp;
        return proceeded.err().map(failed).unwrap_or_default();
    }
    if asked(state.acp.prompt_id) {
        if let Some(error) = error {
            return failed(error);
        }
        state.turn += 1;
        let outcome = match result.get("stopReason").and_then(Value::as_str) {
            Some("cancelled") => (SessionState::Cancelled, None),
            Some("refusal") => (
                SessionState::Failed,
                Some("the agent refused the prompt".to_string()),
            ),
            Some("max_tokens") => (
                SessionState::Finished,
                Some("stopped at the token limit".to_string()),
            ),
            _ => (SessionState::Finished, None),
        };
        let mut events = Vec::new();
        // Others send numbers too, without saying what they are counted over.
        if state.acp.built_in && result["usage"].is_object() {
            let count = |name: &str| result["usage"][name].as_u64().unwrap_or(0);
            events.push(AgentEvent::Usage {
                usage: Usage {
                    input_tokens: count("inputTokens"),
                    output_tokens: count("outputTokens"),
                    cache_read_tokens: count("cachedReadTokens"),
                    reasoning_tokens: count("thoughtTokens"),
                    cost_usd: None,
                },
            });
        }
        if state.acp.throwaway
            && state.acp.can_delete
            && let Some(session) = state.vendor_session_id.clone()
        {
            let (_, line) = state
                .acp
                .request("session/delete", json!({"sessionId": session}));
            state.outbox.push(line);
        }
        events.extend([
            AgentEvent::TurnEnd { turn: state.turn },
            AgentEvent::SessionResult {
                state: outcome.0,
                summary: outcome.1,
            },
        ]);
        return events;
    }
    Vec::new()
}

/// Take in what the conversation offers, where `value` says.
fn offered(value: &Value, untouched: bool, state: &mut ParseState) {
    if let Some(offer) = Offer::read(value) {
        state.seen_models = Some(offer.seen(untouched));
        state.acp.offer = offer;
    }
}

/// What a JSON-RPC error says. Agents that answer "Internal error" put the
/// reason in `data`, each in its own place; one that is signed out is told
/// apart by its code, and `login` is what signs it in.
fn error_text(error: &Value, login: &str) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the agent refused the request");
    if error.get("code").and_then(Value::as_i64) == Some(AUTH_REQUIRED) {
        return format!("{message} (to sign in, run `{login}` in a terminal)");
    }
    let data = &error["data"];
    [data, &data["message"], &data["details"]]
        .into_iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|reason| message == "Internal error" && !reason.is_empty())
        .unwrap_or(message)
        .to_string()
}

/// The command a call runs, where the agent says it apart from the title.
fn command_of(call: &Value) -> Option<&str> {
    call.pointer("/rawInput/command")
        .and_then(Value::as_str)
        .filter(|command| !command.trim().is_empty())
}

/// Which of Ginka's own tools a call is, where the built-in agent says so.
fn own_tool_of(call: &Value) -> Option<&str> {
    let named = call.pointer("/_meta/ginka")?;
    (named["server"] == "ginka").then(|| named["tool"].as_str())?
}

/// The text an agent attached to a call.
fn texts(call: &Value) -> impl Iterator<Item = &str> {
    call.get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|content| content.pointer("/content/text").and_then(Value::as_str))
}

/// The turn cannot go on. Ending it is what closes the agent's input.
fn failed(message: String) -> Vec<AgentEvent> {
    vec![AgentEvent::SessionResult {
        state: SessionState::Failed,
        summary: Some(message),
    }]
}

/// The agent asks before doing something: answered at once in `auto`, put in
/// front of the reader otherwise.
fn permission_request(id: &Value, params: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let options: Vec<(String, String, String)> = params
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| {
            Some((
                option.get("name")?.as_str()?.to_string(),
                option.get("optionId")?.as_str()?.to_string(),
                option
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ))
        })
        .collect();
    if state.acp.auto_approve
        && let Some((_, option, _)) = options
            .iter()
            .find(|(_, _, kind)| kind == "allow_once")
            .or_else(|| {
                options
                    .iter()
                    .find(|(_, _, kind)| kind.starts_with("allow"))
            })
    {
        state.outbox.push(
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"outcome": {"outcome": "selected", "optionId": option}},
            })
            .to_string(),
        );
        return Vec::new();
    }
    let question = params
        .pointer("/toolCall/title")
        .and_then(Value::as_str)
        .or_else(|| {
            params
                .pointer("/toolCall/toolCallId")
                .and_then(Value::as_str)
                .and_then(|call| state.acp.tools.get(call).map(|(_, title)| title.as_str()))
        })
        .unwrap_or("The agent asks for permission")
        .to_string();
    // A title can be no more than the tool's name, or cut short. What is
    // being allowed has to be readable, so whatever it leaves out follows.
    let call = &params["toolCall"];
    let question = command_of(call)
        .into_iter()
        .chain(texts(call))
        .map(str::trim)
        .fold(question, |said, more| {
            if said.contains(more) {
                said
            } else {
                format!("{said}\n\n{more}")
            }
        });
    let standing = command_of(call).filter(|_| state.acp.built_in);
    let tool = own_tool_of(call).filter(|_| state.acp.built_in);
    let mut request = json!({
        "standing": standing,
        "tool": tool,
        "rpc": id,
        "options": options
            .iter()
            .map(|(name, option, _)| json!([name, option]))
            .collect::<Vec<_>>(),
    });
    if let Some(host) = call.pointer("/_meta/ginka/host")
        && tool.is_some()
    {
        request["host"] = host.clone();
    }
    vec![AgentEvent::AskUser {
        id: request.to_string(),
        question,
        options: options.into_iter().map(|(name, _, _)| name).collect(),
        questions: Vec::new(),
    }]
}

/// One `session/update`.
fn update(update: &Value, state: &mut ParseState) -> Vec<AgentEvent> {
    let text = || {
        update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            state.streaming = true;
            let text = text();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::TextDelta { text }]
            }
        }
        Some("agent_thought_chunk") => {
            let text = text();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![AgentEvent::Reasoning { text }]
            }
        }
        Some("tool_call") => {
            let Some(call) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            let kind = activity_kind(update.get("kind").and_then(Value::as_str));
            let title = command_of(update)
                .or_else(|| update.get("title").and_then(Value::as_str))
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(kind.as_str())
                .to_string();
            state
                .acp
                .tools
                .insert(call.to_string(), (kind, title.clone()));
            let mut events = vec![AgentEvent::ToolCall {
                activity: activity(call, kind, &title, None, false, false),
            }];
            events.extend(settled(call, update, state));
            events
        }
        Some("tool_call_update") => {
            let Some(call) = update.get("toolCallId").and_then(Value::as_str) else {
                return Vec::new();
            };
            // Some agents announce a call before they know what it is, and
            // say so here: the call is sent again, under the same id.
            let mut events = Vec::new();
            if let Some(entry) = state.acp.tools.get_mut(call) {
                let before = entry.clone();
                if let Some(kind) = update.get("kind").and_then(Value::as_str) {
                    entry.0 = activity_kind(Some(kind));
                }
                if let Some(title) =
                    command_of(update).or_else(|| update.get("title").and_then(Value::as_str))
                {
                    entry.1 = title.to_string();
                }
                if *entry != before {
                    events.push(AgentEvent::ToolCall {
                        activity: activity(call, entry.0, &entry.1, None, false, false),
                    });
                }
            }
            events.extend(settled(call, update, state));
            events
        }
        Some("plan") => {
            let tasks: Vec<TaskItem> = update
                .get("entries")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let status = match entry.get("status").and_then(Value::as_str)? {
                        "completed" => TaskStatus::Completed,
                        "in_progress" => TaskStatus::InProgress,
                        _ => TaskStatus::Pending,
                    };
                    Some(TaskItem::new(entry.get("content")?.as_str()?, status))
                })
                .take(ActivityItem::MAX_TASKS)
                .collect();
            vec![AgentEvent::ToolCall {
                activity: ActivityItem {
                    tasks: Some(tasks),
                    ..activity("plan", ActivityKind::Plan, "Plan", None, false, true)
                },
            }]
        }
        Some("config_option_update") => {
            offered(update, false, state);
            Vec::new()
        }
        Some("available_commands_update") => vec![AgentEvent::Commands {
            commands: update
                .get("availableCommands")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|command| command.get("name")?.as_str().map(str::to_string))
                .collect(),
        }],
        _ => Vec::new(),
    }
}

/// The result of a call, once its status says it is over.
fn settled(call: &str, update: &Value, state: &ParseState) -> Vec<AgentEvent> {
    let failed = match update.get("status").and_then(Value::as_str) {
        Some("completed") => false,
        Some("failed") => true,
        _ => return Vec::new(),
    };
    let (kind, title) = state
        .acp
        .tools
        .get(call)
        .cloned()
        .unwrap_or((ActivityKind::Tool, "tool".to_string()));
    let detail: Vec<&str> = texts(update)
        // A call that was turned down may say so only here.
        .chain(update.pointer("/rawOutput/message").and_then(Value::as_str))
        .collect();
    let detail = (!detail.is_empty()).then(|| detail.join("\n"));
    vec![AgentEvent::ToolResult {
        activity: activity(call, kind, &title, detail, failed, true),
    }]
}

fn activity(
    id: &str,
    kind: ActivityKind,
    title: &str,
    detail: Option<String>,
    failed: bool,
    complete: bool,
) -> ActivityItem {
    ActivityItem {
        id: Some(id.to_string()),
        kind,
        title: title.to_string(),
        tasks: None,
        detail,
        failed,
        complete,
    }
}

/// ACP's tool kinds, in our vocabulary.
fn activity_kind(kind: Option<&str>) -> ActivityKind {
    match kind {
        Some("execute") => ActivityKind::Command,
        Some("edit" | "delete" | "move") => ActivityKind::FileChange,
        Some("search") => ActivityKind::Search,
        Some("think") => ActivityKind::Reasoning,
        _ => ActivityKind::Tool,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begun(access: AccessMode, resume: Option<&str>) -> (AcpDriver, ParseState, Vec<String>) {
        let driver = AcpDriver::gemini();
        let mut state = ParseState::default();
        let spec = SessionSpec::new("/tmp/wt", "hello").with_access_mode(access);
        let opening = driver.begin(&spec, resume, &mut state);
        (driver, state, opening)
    }

    fn feed(driver: &AcpDriver, state: &mut ParseState, line: Value) -> Vec<AgentEvent> {
        driver.parse_line(&line.to_string(), state)
    }

    fn sent(state: &mut ParseState) -> Vec<Value> {
        state
            .outbox
            .drain(..)
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    #[test]
    fn the_cli_is_started_in_acp_mode() {
        let command = AcpDriver::opencode().start_command(&SessionSpec::new("/tmp/wt", "x"));
        assert_eq!(command.program, "opencode");
        assert_eq!(command.args, vec!["acp"]);
        assert_eq!(
            AcpDriver::gemini()
                .start_command(&SessionSpec::new("/tmp/wt", "x"))
                .args,
            vec!["--experimental-acp"]
        );
    }

    #[test]
    fn a_throwaway_question_runs_on_the_kind_of_model_offered_and_is_deleted() {
        for (offered, chosen) in [
            (&["pro-3", "swift-3-flash", "flash"][..], Some("flash")),
            (&["pro-3", "swift-3-flash"][..], Some("swift-3-flash")),
            (&["pro-3"][..], None),
        ] {
            let driver = AcpDriver::gemini();
            let mut state = ParseState::default();
            let spec = SessionSpec::new("/tmp/wt", "hello")
                .with_model(Some("flash".into()))
                .with_throwaway(true);
            driver.begin(&spec, None, &mut state);
            feed(
                &driver,
                &mut state,
                json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1,
                    "agentCapabilities": {"sessionCapabilities": {"delete": {}}}}}),
            );
            sent(&mut state);
            let models: Vec<Value> = offered
                .iter()
                .map(|id| json!({"modelId": id, "name": id}))
                .collect();
            feed(
                &driver,
                &mut state,
                json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s-1",
                    "models": {"currentModelId": "pro-3", "availableModels": models}}}),
            );
            let mut next = sent(&mut state).remove(0);
            if let Some(chosen) = chosen {
                assert_eq!(next["method"], "session/set_model");
                assert_eq!(next["params"]["modelId"], chosen);
                let answer = json!({"jsonrpc": "2.0", "id": next["id"], "result": {}});
                feed(&driver, &mut state, answer);
                next = sent(&mut state).remove(0);
            }
            assert_eq!(next["method"], "session/prompt");
            let end = json!({"jsonrpc": "2.0", "id": next["id"],
                "result": {"stopReason": "end_turn"}});
            feed(&driver, &mut state, end);
            let last = sent(&mut state).remove(0);
            assert_eq!(last["method"], "session/delete");
            assert_eq!(last["params"]["sessionId"], "s-1");
        }
    }

    #[test]
    fn a_turn_is_initialize_then_a_new_session_then_the_prompt() {
        let (driver, mut state, opening) = begun(AccessMode::Ask, None);
        let first: Value = serde_json::from_str(&opening[0]).unwrap();
        assert_eq!(first["method"], "initialize");
        assert_eq!(first["params"]["protocolVersion"], 1);

        feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}}),
        );
        let open = sent(&mut state);
        assert_eq!(open[0]["method"], "session/new");
        assert_eq!(open[0]["params"]["cwd"], "/tmp/wt");

        let events = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s-1"}}),
        );
        assert_eq!(state.vendor_session_id.as_deref(), Some("s-1"));
        assert!(matches!(&events[..], [AgentEvent::Connected { .. }]));
        let prompt = sent(&mut state);
        assert_eq!(prompt[0]["method"], "session/prompt");
        assert_eq!(prompt[0]["params"]["sessionId"], "s-1");
        assert_eq!(prompt[0]["params"]["prompt"][0]["text"], "hello");

        let said = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-1",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}}}}),
        );
        assert_eq!(said, vec![AgentEvent::TextDelta { text: "hi".into() }]);

        let end = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 3, "result": {"stopReason": "end_turn"}}),
        );
        assert_eq!(
            end,
            vec![
                AgentEvent::TurnEnd { turn: 1 },
                AgentEvent::SessionResult {
                    state: SessionState::Finished,
                    summary: None
                }
            ]
        );
    }

    #[test]
    fn a_server_over_http_is_for_an_agent_that_takes_them() {
        let servers = vec![
            crate::tools::McpServer::stdio("near", "near", ["mcp"], vec![("A".into(), "b".into())]),
            crate::tools::McpServer {
                name: "far".into(),
                transport: McpTransport::Http {
                    url: "https://far.example/mcp".into(),
                    headers: vec![("Authorization".into(), "Bearer key".into())],
                },
            },
        ];
        let near = json!({"name": "near", "command": "near", "args": ["mcp"],
            "env": [{"name": "A", "value": "b"}]});
        let far = json!({"type": "http", "name": "far", "url": "https://far.example/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer key"}]});
        for (capabilities, handed) in [
            (json!({}), json!([near])),
            (
                json!({"mcpCapabilities": {"http": true}}),
                json!([near, far]),
            ),
        ] {
            let driver = AcpDriver::gemini();
            let mut state = ParseState::default();
            let spec = SessionSpec::new("/w", "go").with_mcp_servers(servers.clone());
            assert!(
                driver
                    .start_command(&spec)
                    .args
                    .iter()
                    .all(|arg| !arg.contains("key"))
            );
            driver.begin(&spec, None, &mut state);
            feed(
                &driver,
                &mut state,
                json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": capabilities}}),
            );
            assert_eq!(sent(&mut state)[0]["params"]["mcpServers"], handed);
        }
    }

    #[test]
    fn other_folders_go_over_the_protocol_or_as_the_agents_own_flag() {
        let spec = SessionSpec::new("/w", "go").with_folders(vec!["/a b".into(), "/c".into()]);
        for (capabilities, handed) in [
            (json!({"additionalDirectories": {}}), json!(["/a b", "/c"])),
            (json!({}), Value::Null),
        ] {
            let driver = AcpDriver::kimi();
            let mut state = ParseState::default();
            driver.begin(&spec, None, &mut state);
            feed(
                &driver,
                &mut state,
                json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": {"sessionCapabilities": capabilities}}}),
            );
            assert_eq!(
                sent(&mut state)[0]["params"]["additionalDirectories"],
                handed
            );
        }
        let flags = |driver: AcpDriver| {
            let args = driver.start_command(&spec).args;
            args[args.len().saturating_sub(4)..].to_vec()
        };
        for driver in [AcpDriver::gemini(), AcpDriver::qwen()] {
            assert_eq!(
                flags(driver),
                [
                    "--include-directories",
                    "/a b",
                    "--include-directories",
                    "/c"
                ]
            );
        }
        assert_eq!(
            flags(AcpDriver::copilot()),
            ["--add-dir", "/a b", "--add-dir", "/c"]
        );
    }

    #[test]
    fn a_conversation_is_reloaded_where_the_agent_can_and_its_replay_is_not_recorded() {
        let (driver, mut state, _) = begun(AccessMode::Ask, Some("s-9"));
        feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 1, "result": {"agentCapabilities": {"loadSession": true}}}),
        );
        let open = sent(&mut state);
        assert_eq!(open[0]["method"], "session/load");
        assert_eq!(open[0]["params"]["sessionId"], "s-9");
        let replay = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-9",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "old"}}}}),
        );
        assert!(replay.is_empty(), "already in the transcript");
        feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 2, "result": null}),
        );
        assert_eq!(sent(&mut state)[0]["params"]["sessionId"], "s-9");
    }

    #[test]
    fn a_conversation_the_agent_cannot_reload_starts_a_new_one() {
        let (driver, mut state, _) = begun(AccessMode::Ask, Some("s-9"));
        feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
        );
        assert_eq!(sent(&mut state)[0]["method"], "session/new");
    }

    #[test]
    fn a_permission_request_is_asked_and_answered_with_the_option_chosen() {
        let (driver, mut state, _) = begun(AccessMode::Ask, None);
        let events = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
            "sessionId": "s-1",
            "toolCall": {"toolCallId": "c1", "title": "Run cargo test"},
            "options": [
                {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                {"optionId": "no", "name": "Reject", "kind": "reject_once"}
            ]}}),
        );
        let [
            AgentEvent::AskUser {
                id,
                question,
                options,
                ..
            },
        ] = &events[..]
        else {
            panic!("expected a question, got {events:?}");
        };
        assert_eq!(question, "Run cargo test");
        assert_eq!(options, &["Allow", "Reject"]);
        let reply: Value =
            serde_json::from_str(&driver.encode_response(id, "Allow").unwrap()).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["result"]["outcome"]["optionId"], "yes");
        let declined: Value =
            serde_json::from_str(&driver.encode_response(id, "something else").unwrap()).unwrap();
        assert_eq!(declined["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn in_auto_a_permission_request_is_allowed_without_asking() {
        let (driver, mut state, _) = begun(AccessMode::Auto, None);
        let events = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 7, "method": "session/request_permission", "params": {
            "options": [
                {"optionId": "always", "name": "Always", "kind": "allow_always"},
                {"optionId": "once", "name": "Allow", "kind": "allow_once"}
            ]}}),
        );
        assert!(events.is_empty());
        assert_eq!(
            sent(&mut state)[0]["result"]["outcome"]["optionId"],
            "once",
            "the narrowest allowance"
        );
    }

    #[test]
    fn a_tool_call_arrives_as_a_call_and_its_result() {
        let (driver, mut state, _) = begun(AccessMode::Ask, None);
        let call = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {
                "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "cargo test",
                "kind": "execute", "status": "pending"}}}),
        );
        assert!(matches!(
            &call[..],
            [AgentEvent::ToolCall { activity }] if activity.kind == ActivityKind::Command
        ));
        let result = feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {
                "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": "1 failed"}}]}}}),
        );
        let [AgentEvent::ToolResult { activity }] = &result[..] else {
            panic!("expected a result, got {result:?}");
        };
        assert!(activity.failed);
        assert_eq!(activity.title, "cargo test");
        assert_eq!(activity.detail.as_deref(), Some("1 failed"));
    }

    #[test]
    fn a_request_this_client_does_not_serve_is_refused_rather_than_left_waiting() {
        let (driver, mut state, _) = begun(AccessMode::Ask, None);
        feed(
            &driver,
            &mut state,
            json!({"jsonrpc": "2.0", "id": 4, "method": "fs/read_text_file", "params": {}}),
        );
        let reply = sent(&mut state);
        assert_eq!(reply[0]["id"], 4);
        assert_eq!(reply[0]["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn a_line_that_is_not_json_rpc_is_counted() {
        let (driver, mut state, _) = begun(AccessMode::Ask, None);
        driver.parse_line("Loading extensions…", &mut state);
        assert_eq!(state.unrecognized, 1);
        assert!(state.understood_nothing());
    }

    #[test]
    fn the_version_is_the_first_number_printed() {
        let driver = AcpDriver::opencode();
        assert_eq!(driver.parse_version("0.9.1\n").as_deref(), Some("0.9.1"));
        assert_eq!(
            driver.parse_version("opencode v1.2.3").as_deref(),
            Some("1.2.3")
        );
        assert_eq!(driver.parse_version("unknown"), None);
    }
}
