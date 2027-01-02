//! The agent driver abstraction.
//!
//! A driver knows two things no other layer does: how to invoke one vendor's
//! CLI, and how to turn its output into [`AgentEvent`]s. Everything else about
//! running an agent — spawning, cancelling, persisting, pushing to clients —
//! is the same for every vendor and lives in [`crate::agent`].
//!
//! Both halves of a driver are pure: [`AgentDriver::start_command`] returns a
//! description of a command rather than running one, and
//! [`AgentDriver::parse_line`] is a function from a line to events. That is
//! what makes vendor formats testable against recorded fixtures instead of
//! against a live CLI (`docs/roadmap.md` §7 R6).

pub mod acp;
pub mod activity;
pub mod claude;
pub mod codex;
pub mod codex_app;
pub mod event;
pub mod probe;
pub mod process;
pub mod spec;
pub mod testing;
pub use activity::{ActivityItem, ActivityKind};
pub use claude::{ClaudeDriver, ClaudeSession, ClaudeStream};
pub use event::{AgentEvent, DriverError};

pub use probe::{ProbeResult, probe, probe_with_arg, resolve_binary, resolve_binary_in};
pub use process::AgentProcess;
/// What the `claude` driver's own command builder takes. The `SessionSpec`
/// below is the wider one the supervisor starts a session from.
pub use spec::SessionSpec as ProcessSessionSpec;

use anyhow::Result;
use ginka_protocol::model::{PlanUsage, ResetOutcome};
pub use ginka_protocol::provider::ProviderModel;
use ginka_protocol::provider::{AccessMode, OptionOutcome, SessionOptions};
use std::path::PathBuf;
use std::sync::Arc;

/// A short-lived process that answers with an account's rate-limit windows
/// (`docs/accounts.md` §6).
///
/// Described rather than run, like every other command a driver produces.
/// `input` is written to the process line by line once it starts; the
/// driver's [`AgentDriver::parse_plan_usage`] reads the lines it prints
/// until one of them is the answer, and the process is stopped then rather
/// than waited for — a server that was told to read one thing does not exit
/// on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanUsageProbe {
    /// The process to start; spawned, never waited on.
    pub command: CommandSpec,
    /// Lines written to its stdin once it starts, in order (JSON-RPC messages
    /// for Codex's app server).
    pub input: Vec<String>,
}

/// A short-lived process that answers with the provider's current model list.
///
/// The request is described here because a catalogue is vendor-owned and can
/// change independently of Ginka. A driver's static [`AgentDriver::models`]
/// list is used whenever this probe is absent, times out, or cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCatalogueProbe {
    /// The long-running provider endpoint to start.
    pub command: CommandSpec,
    /// JSONL requests written to the endpoint in order.
    pub input: Vec<String>,
}

/// The models an agent offered when it opened a conversation, for an agent
/// that says it nowhere else ([`AgentDriver::learns_models`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenModels {
    /// What it offered, in its own order. One is marked the default only when
    /// the agent had been told nothing, so what it had chosen was its own.
    pub models: Vec<ProviderModel>,
    /// The model in use, whose reasoning levels are the ones known for sure:
    /// an agent may only say them for that one.
    pub current: Option<String>,
}

impl SeenModels {
    /// This list, with what `known` still says that it leaves out: the
    /// default, and the reasoning levels of models not in use.
    pub fn onto(mut self, known: &[ProviderModel]) -> Vec<ProviderModel> {
        let has_default = self.models.iter().any(|model| model.is_default);
        for model in &mut self.models {
            let Some(before) = known.iter().find(|before| before.id == model.id) else {
                continue;
            };
            if !has_default {
                model.is_default = before.is_default;
            }
            if model.reasoning_efforts.is_empty() && self.current.as_ref() != Some(&model.id) {
                model.reasoning_efforts = before.reasoning_efforts.clone();
            }
        }
        self.models
    }
}

/// One provider-owned manual compaction process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionSpec {
    /// The long-running provider endpoint to start.
    pub command: CommandSpec,
    /// Protocol messages written to the endpoint after it starts.
    pub input: Vec<String>,
}

/// A command to run, described rather than executed.
///
/// Returning this instead of a `std::process::Command` is what lets a test
/// assert which flags a driver chose without spawning anything.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandSpec {
    /// Executable to run: a path, or a bare name resolved on `PATH`.
    pub program: String,
    /// Arguments, in order, not passed through a shell.
    pub args: Vec<String>,
    /// Extra environment for the child, on top of the sanitized inherited one.
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
    /// Build a spec for `program` with no arguments.
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
        }
    }

    /// Append one argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Append several arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Add an environment variable for the child.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// What a session is being started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpec {
    /// The worktree the agent runs in. Agents are scoped to one workspace.
    pub workspace_path: PathBuf,
    /// The project's other folders, which the agent may read and change as it
    /// may the worktree.
    pub folders: Vec<PathBuf>,
    /// The opening prompt.
    pub prompt: String,
    /// What the agent is told before the prompt, and the transcript is not:
    /// the digest of a conversation moved here from another agent
    /// (`crate::handoff`). Sent once, on the turn that carries it.
    pub preamble: Option<String>,
    /// The skills a prompt can call by `$name`.
    pub skills: crate::skill_calls::SkillCalls,
    /// The prompt with its calls resolved for the agent, set as a turn
    /// starts. The transcript keeps [`SessionSpec::prompt`].
    pub resolved_prompt: Option<String>,
    /// Model id to run; `None` lets the CLI pick its default.
    pub model: Option<String>,
    /// The user added that model themselves: it runs although the agent does
    /// not list it, and whether it exists is the agent's to say.
    pub model_added: bool,
    /// Provider reasoning level passed on every turn.
    pub reasoning_effort: Option<String>,
    /// Provider service tier passed on every turn.
    pub service_tier: Option<String>,
    /// What the agent may do without asking. A launch argument on every
    /// transport this build drives, so it is fixed for the process.
    pub access_mode: AccessMode,
    /// This turn alone runs narrower than its conversation (`/plan`). Not read
    /// off the two modes: the conversation's can change while the turn runs.
    pub narrowed: bool,
    /// Extra environment, used by tests to point a driver at a fake agent.
    pub env: Vec<(String, String)>,
    /// The MCP servers the agent is told about (`crate::tools`). Each driver
    /// puts them on the command line in its vendor's own way.
    pub mcp_servers: Vec<crate::tools::McpServer>,
    /// Where the daemon keeps attachments, for a driver that hands over those
    /// a prompt mentions rather than only naming them.
    pub attachments: Option<PathBuf>,
    /// Resume as a branch of the vendor's thread rather than a continuation
    /// of it: the first turn of a fork that shares the original's thread
    /// (only for a driver whose [`AgentDriver::branches_threads`] is true).
    pub fork_thread: bool,
    /// One question with its whole context in the prompt: the vendor keeps no
    /// record of it, and runs none of the user's hooks or servers for it,
    /// where its CLI can be told so ([`AgentDriver::forgets_one_shots`]).
    pub one_shot: bool,
}

impl SessionSpec {
    /// A session in `workspace_path` opening with `prompt`.
    pub fn new(workspace_path: impl Into<PathBuf>, prompt: impl Into<String>) -> Self {
        Self {
            workspace_path: workspace_path.into(),
            folders: Vec::new(),
            prompt: prompt.into(),
            preamble: None,
            skills: Default::default(),
            resolved_prompt: None,
            model: None,
            model_added: false,
            reasoning_effort: None,
            service_tier: None,
            access_mode: AccessMode::default(),
            narrowed: false,
            env: Vec::new(),
            mcp_servers: Vec::new(),
            attachments: None,
            fork_thread: false,
            one_shot: false,
        }
    }

    /// Make this [one question](SessionSpec::one_shot) and not a conversation.
    pub fn as_one_shot(mut self) -> Self {
        self.one_shot = true;
        self
    }

    /// Say whether the model is one the user added
    /// ([`SessionSpec::model_added`]).
    pub fn with_model_added(mut self, added: bool) -> Self {
        self.model_added = added;
        self
    }

    /// Resume as a branch of the vendor's thread ([`SessionSpec::fork_thread`]).
    pub fn with_fork_thread(mut self, fork: bool) -> Self {
        self.fork_thread = fork;
        self
    }

    /// Let the agent into these folders too ([`SessionSpec::folders`]).
    pub fn with_folders(mut self, folders: Vec<PathBuf>) -> Self {
        self.folders = folders;
        self
    }

    /// [`SessionSpec::agent_prompt`] with the other folders named after it,
    /// for an agent that is not told of them any other way. After it, because
    /// some agents read a command only at the very start.
    fn prompt_naming_folders(&self) -> String {
        let prompt = self.agent_prompt();
        if self.folders.is_empty() {
            return prompt;
        }
        let folders: String = self
            .folders
            .iter()
            .map(|folder| format!("\n- {}", folder.display()))
            .collect();
        format!(
            "{prompt}\n\n---\n\nThis project has other folders beside the working directory, \
             and you may read and change files in them where the task needs it:{folders}"
        )
    }

    /// Tell the agent about these MCP servers.
    pub fn with_mcp_servers(mut self, servers: Vec<crate::tools::McpServer>) -> Self {
        self.mcp_servers = servers;
        self
    }

    /// Say where attachments are kept ([`SessionSpec::attachments`]).
    pub fn with_attachments(mut self, root: impl Into<PathBuf>) -> Self {
        self.attachments = Some(root.into());
        self
    }

    /// Put `preamble` in front of the prompt, for the agent's eyes only.
    pub fn with_preamble(mut self, preamble: Option<String>) -> Self {
        self.preamble = preamble.filter(|text| !text.trim().is_empty());
        self
    }

    /// Let the prompts call these skills.
    pub fn with_skills(mut self, skills: crate::skill_calls::SkillCalls) -> Self {
        self.skills = skills;
        self
    }

    /// The message the agent is actually sent: the preamble, when there is
    /// one, then the prompt. The transcript records only the prompt, because
    /// the preamble is addressed to the agent and the reader has the original.
    pub fn agent_prompt(&self) -> String {
        let prompt = self.resolved_prompt.as_ref().unwrap_or(&self.prompt);
        match &self.preamble {
            Some(preamble) => format!("{preamble}\n\n---\n\n{prompt}"),
            None => prompt.clone(),
        }
    }

    /// Ask for a specific model.
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model;
        self
    }

    /// Ask for a provider reasoning level.
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort;
        self
    }

    /// Ask for a provider service tier.
    pub fn with_service_tier(mut self, tier: Option<String>) -> Self {
        self.service_tier = tier;
        self
    }

    /// Fix what the agent may do without asking.
    pub fn with_access_mode(mut self, access_mode: AccessMode) -> Self {
        self.access_mode = access_mode;
        self
    }

    /// Say that this turn alone runs narrower than its conversation.
    pub fn with_narrowed(mut self, narrowed: bool) -> Self {
        self.narrowed = narrowed;
        self
    }

    /// Add an environment variable for the agent process.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// The turn a message is sent into, for a transport that asks for it by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAt {
    /// The vendor's id of the conversation.
    pub thread: String,
    /// The vendor's id of the turn that is running.
    pub turn: String,
}

/// What the id of a steering request starts with; the message's own follows.
const STEER: &str = "steer-";

/// The request id message `id` goes into a turn under.
fn steer_id(id: u64) -> String {
    format!("{STEER}{id}")
}

/// The message a request id made by [`steer_id`] stands for.
fn steered_id(value: &serde_json::Value) -> Option<u64> {
    value.as_str()?.strip_prefix(STEER)?.parse().ok()
}

/// What a driver carries between the lines of one session.
///
/// Vendors put the session id in a preamble and the accounting in a postscript,
/// and some of them stream a message twice — once as deltas and once whole. The
/// state is where that context lives, so `parse_line` stays a function.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParseState {
    /// The vendor's own id for this conversation, once it has told us. This is
    /// what a resume is built from.
    pub vendor_session_id: Option<String>,
    /// Set once the vendor has streamed a text delta, after which whole
    /// messages are ignored — otherwise every reply would be recorded twice.
    pub streaming: bool,
    /// Turn boundaries seen so far. Checkpoints are taken at these.
    pub turn: u32,
    /// Lines this driver understood.
    pub recognized: usize,
    /// Lines it did not. A session that ends with only these has hit a format
    /// change, and says so rather than reporting an empty success.
    pub unrecognized: usize,
    /// The `claude` reader's own state. Parsing is a fold over a session's
    /// lines — a tool result has to find the call it belongs to — so the state
    /// travels with the session rather than with the driver, which is shared.
    pub stream: claude::ClaudeStream,
    /// Lines the driver wants written to the agent's input, drained by the
    /// supervisor after every line it parses. How a transport that is a
    /// conversation — ACP answers `session/new` before it can be prompted —
    /// replies without the parser doing any I/O.
    pub outbox: Vec<String>,
    /// What became of messages sent into the turn, by their id: whether the
    /// model was given it. Taken by the supervisor after every line.
    pub steered: Vec<(u64, bool)>,
    /// The turn a message can be sent into, while there is one and the
    /// transport names it.
    pub turn_at: Option<TurnAt>,
    /// The models the agent just said it offers, taken by whoever keeps them.
    pub seen_models: Option<SeenModels>,
    /// The ACP driver's half of the exchange.
    pub acp: acp::AcpState,
    /// The Codex app server's half of the exchange.
    pub codex: codex_app::AppState,
}

impl ParseState {
    /// Whether the driver failed to understand anything the agent said.
    ///
    /// This is the honest reading of a vendor that changed its output format:
    /// the process may well have exited zero, and reporting that as a finished
    /// session with an empty transcript is worse than reporting a failure.
    pub fn understood_nothing(&self) -> bool {
        self.recognized == 0 && self.unrecognized > 0
    }
}

/// The choice that lets what a card asks go ahead once.
pub const ALLOW: &str = "Allow";
/// The choice that lets it, and the same again, go ahead for the session.
pub const ALLOW_SESSION: &str = "Allow for this session";

/// One vendor's CLI, normalized.
pub trait AgentDriver: Send + Sync + 'static {
    /// The stable id used in the protocol and stored on sessions.
    fn id(&self) -> &'static str;

    /// What the agent picker shows.
    fn display_name(&self) -> &'static str;

    /// The models this driver offers. May be empty when the vendor decides.
    fn models(&self) -> Vec<ProviderModel>;

    /// How to ask the provider for its current model catalogue.
    fn model_catalogue_probe(&self) -> Option<ModelCatalogueProbe> {
        None
    }

    /// Read a complete catalogue from one line printed by the probe.
    fn parse_model_catalogue(&self, _line: &str) -> Option<Vec<ProviderModel>> {
        None
    }

    /// Whether the agent runs a model it does not list. Most of those on ACP
    /// refuse one, and list whatever their own configuration adds.
    fn takes_unlisted_models(&self) -> bool {
        false
    }

    /// Whether the agent only says what models it has once a conversation is
    /// open, so the daemon keeps what each turn showed
    /// ([`ParseState::seen_models`]).
    fn learns_models(&self) -> bool {
        false
    }

    /// Open a conversation in `cwd` only to see what models there are, for a
    /// driver that [learns them](AgentDriver::learns_models). Used when
    /// nothing is known yet: some agents keep the empty conversation.
    fn browse_models(
        &self,
        _cwd: &std::path::Path,
        _state: &mut ParseState,
    ) -> Option<ModelCatalogueProbe> {
        None
    }

    /// The binary this driver would run.
    fn program(&self) -> &str;

    /// A command that reports whether the CLI is installed, and its version.
    fn probe_command(&self) -> CommandSpec;

    /// The release of an agent Ginka installed itself, which is then known
    /// and not asked for: whether an agent takes `--version` is not.
    fn release(&self) -> Option<&str> {
        None
    }

    /// Whether a conversation can be picked up again by the vendor's id for
    /// it. One that cannot is told what was said so far on every turn.
    fn remembers(&self) -> bool {
        true
    }

    /// Read a version out of what [`AgentDriver::probe_command`] printed.
    ///
    /// Vendors decorate it — `2.1.241 (Claude Code)`, `codex-cli 0.144.1` — so
    /// each driver knows where its own number is.
    fn parse_version(&self, output: &str) -> Option<String>;

    /// A command that reports whether the user is signed in, when the vendor
    /// offers one. `None` means this driver cannot tell, which is different
    /// from knowing the user is signed out.
    fn auth_command(&self) -> Option<CommandSpec> {
        None
    }

    /// Read the answer to [`AgentDriver::auth_command`].
    ///
    /// Returns `(signed in, what it said)`. A driver that cannot make sense of
    /// the output returns `None` rather than guessing: reporting a working
    /// agent as signed out would stop a user from starting it.
    fn parse_auth(&self, _output: &str) -> Option<(bool, Option<String>)> {
        None
    }

    /// Who the login is, from the same answer as [`AgentDriver::parse_auth`].
    /// Only what the vendor states: a driver whose CLI does not say returns
    /// `None`, never a guess from a file it would have to reverse-engineer.
    fn parse_identity(&self, _output: &str) -> Option<ginka_protocol::model::AccountIdentity> {
        None
    }

    /// The command that starts a fresh session.
    fn start_command(&self, spec: &SessionSpec) -> CommandSpec;

    /// What to write to the agent's input as soon as it starts, with
    /// whatever the driver needs to carry through the turn put in `state`.
    ///
    /// Empty for transports that take the whole turn on the command line. A
    /// driver that returns lines here is started with its input open, and
    /// the turn's end closes it.
    fn begin(
        &self,
        _spec: &SessionSpec,
        _vendor_session_id: Option<&str>,
        _state: &mut ParseState,
    ) -> Vec<String> {
        Vec::new()
    }

    /// Whether a [one-shot question](SessionSpec::one_shot) leaves nothing in
    /// the vendor's own list of conversations, so that one can be asked
    /// without the reader having asked for it.
    fn forgets_one_shots(&self) -> bool {
        false
    }

    /// The command that continues the vendor session `vendor_session_id`.
    ///
    /// Resume is what makes a transcript worth persisting: the daemon can be
    /// restarted and the conversation picked up rather than replayed.
    fn resume_command(&self, spec: &SessionSpec, vendor_session_id: &str) -> CommandSpec;

    /// Normalize one line of the agent's stdout.
    ///
    /// Returns every event the line carried, which may be none. Unrecognized
    /// lines are counted in `state` rather than raised: vendors print
    /// diagnostics on stdout, and one unknown line is not a failed session.
    fn parse_line(&self, line: &str, state: &mut ParseState) -> Vec<AgentEvent>;

    /// Whether a user message can be written into a turn that is already
    /// running.
    ///
    /// A transport that says yes is handed the message on its standard input
    /// as it works; one that says no gets it as the next turn instead
    /// (`docs/roadmap.md` §3.3 N1). Saying yes also means the prompt itself
    /// arrives that way, so `start_command` must not put it on the command
    /// line.
    fn supports_steer(&self) -> bool {
        false
    }

    /// Whether a message sent into a running turn is answered once the model
    /// has been given it ([`AgentDriver::encode_steer`]).
    fn confirms_steer(&self) -> bool {
        false
    }

    /// The message `id` for the turn that is running, on a transport that
    /// says what became of it: [`ParseState::steered`] is filled with the
    /// answers. Attachments are kept in `attachments`, and `at` is the last
    /// [`ParseState::turn_at`]. `None` from a transport that
    /// [confirms](AgentDriver::confirms_steer) means its turn is not open yet.
    fn encode_steer(
        &self,
        _id: u64,
        _text: &str,
        _attachments: Option<&std::path::Path>,
        _at: Option<&TurnAt>,
    ) -> Option<String> {
        None
    }

    /// Whether the vendor can resume a thread as a new branch of it
    /// ([`SessionSpec::fork_thread`]), so a fork from the end of a
    /// conversation keeps the agent's own memory of it. Without it a fork
    /// starts a thread of its own and is handed the record instead.
    fn branches_threads(&self) -> bool {
        false
    }

    /// Decide whether later turns can use `after` without abandoning the
    /// provider's conversation. Drivers default to the conservative answer;
    /// a transport opts into carrying model, effort and tier on resume.
    fn apply_options(&self, _before: &SessionOptions, _after: &SessionOptions) -> OptionOutcome {
        OptionOutcome::RestartRequired
    }

    /// One user message, in whatever the transport reads from its input.
    /// `None` where there is no such thing.
    fn encode_user_message(&self, _text: &str) -> Option<String> {
        None
    }

    /// Build the provider-owned operation that compacts an idle conversation.
    ///
    /// `None` means manual compaction is not exposed by this transport. The
    /// daemon never guesses a slash command for an unsupported provider.
    fn compaction(&self, _spec: &SessionSpec, _vendor_session_id: &str) -> Option<CompactionSpec> {
        None
    }

    /// Whether the transport can answer a request without ending the turn.
    ///
    /// This is separate from steering: an agent may reject unsolicited input
    /// while still accepting a response to a question it opened.
    fn supports_responses(&self) -> bool {
        false
    }

    /// What a request asks to do, when it is something the user can allow for
    /// good: an exact command, or one of Ginka's own tools. `None` keeps the
    /// card to its own choices. Answering such a request with [`ALLOW`] lets
    /// it go ahead once.
    fn standing_request(&self, _request_id: &str) -> Option<crate::approval::Subject> {
        None
    }

    /// What [`ALLOW_SESSION`] lets a request do again, one key per thing. A
    /// later request goes ahead when all of its keys have been granted. Empty
    /// for a request that is asked about every time.
    ///
    /// An agent is one process per turn, so what it was told for the session
    /// it forgets with the turn; the supervisor is what remembers.
    fn session_grants(&self, _request_id: &str) -> Vec<String> {
        Vec::new()
    }

    /// Encode one answer for the transport's live input stream.
    fn encode_response(&self, _request_id: &str, _response: &str) -> Option<String> {
        None
    }

    /// The environment variable this provider's CLI reads its state directory
    /// from, when it has one (`docs/accounts.md` §4).
    ///
    /// `None` means the CLI keeps one login per machine, and the provider
    /// cannot have a second account. Nothing above the driver spells the
    /// variable's name.
    fn home_variable(&self) -> Option<&'static str> {
        None
    }

    /// Which parts of that directory two logins can have in common, so one
    /// can continue the other's conversations (`docs/accounts.md` §4.1).
    /// `None` means each login keeps its own.
    fn shared_state(&self) -> Option<crate::account::share::SharedState> {
        None
    }

    /// Where the agent finds skills itself, relative to the home directory
    /// and to a project. Empty for one that is not known to look.
    fn skill_roots(&self) -> &'static [&'static str] {
        &[]
    }

    /// `prompt` with its `$name` put as this agent's own call for a skill it
    /// finds itself. `at_start` says nothing comes before it in the message.
    /// `None` where the agent cannot be told, and the skill goes along.
    fn skill_call(&self, _prompt: &str, _name: &str, _at_start: bool) -> Option<String> {
        None
    }

    /// The vendor's own interactive CLI, picking up a thread: what a person
    /// would type to carry a session on in a terminal.
    fn interactive_resume(&self, _vendor_session_id: &str) -> Option<CommandSpec> {
        None
    }

    /// The vendor's own sign-in, to be run in a terminal with the account's
    /// environment. `None` for a CLI that has no such command.
    ///
    /// Ginka never performs a login itself: the browser round-trip and the
    /// token file are the vendor's, written into the account's directory.
    fn login_command(&self) -> Option<CommandSpec> {
        None
    }

    /// What makes the CLI forget an account's sign-in, for one that keeps it
    /// outside the account's directory: deleting the directory would leave it
    /// behind. `None` where the directory is all there is.
    fn logout_command(&self) -> Option<CommandSpec> {
        None
    }

    /// How the vendor's CLI takes an API key it is to keep as its sign-in.
    /// `None` for one that has no way a program can use, or whose key goes in
    /// the account's `env`.
    fn key_handover(&self) -> Option<crate::account::key::KeyHandover> {
        None
    }

    /// How to ask the provider for an account's rate-limit windows without
    /// running a turn. `None` for a provider that cannot be asked.
    fn plan_usage_probe(&self) -> Option<PlanUsageProbe> {
        None
    }

    /// Read the windows out of one line the probe printed, if this is the
    /// line that carries them.
    fn parse_plan_usage(&self, _line: &str) -> Option<PlanUsage> {
        None
    }

    /// How to spend one of the resets an account has earned. `attempt` names
    /// this one request, so that the provider never counts it twice. `None`
    /// for a provider that has no such thing.
    fn reset_credit_probe(&self, _attempt: &str) -> Option<PlanUsageProbe> {
        None
    }

    /// Read what became of it out of one line the probe printed: the outcome,
    /// or the provider's own refusal.
    fn parse_reset_credit(&self, _line: &str) -> Option<Result<ResetOutcome, String>> {
        None
    }
}

/// The drivers this build knows about.
///
/// Order is the order they are offered in; `claude` is first because it is the
/// one the roadmap makes load-bearing.
pub struct Registry {
    drivers: Vec<Arc<dyn AgentDriver>>,
}

impl Registry {
    /// An empty registry.
    pub fn empty() -> Self {
        Self {
            drivers: Vec::new(),
        }
    }

    /// Every driver this build ships, with their default binaries.
    pub fn with_defaults() -> Self {
        Self::from_settings(&Default::default())
    }

    /// Every driver this build ships, with the user's overrides applied.
    ///
    /// An override for an id this build has no driver for is ignored rather
    /// than refused: a settings file outlives the build that reads it, and a
    /// daemon that will not start because of a stale key is worse than one
    /// that starts without it.
    pub fn from_settings(settings: &crate::settings::DaemonSettings) -> Self {
        use ginka_protocol::provider::ProviderKind;

        let mut registry = Self::empty();

        if settings.is_enabled(ProviderKind::Claude) {
            let claude = settings.agents.get("claude");
            let mut driver = claude::ClaudeDriver::with_program(
                claude
                    .and_then(|agent| agent.program.clone())
                    .unwrap_or_else(|| "claude".to_string()),
            );
            for (key, value) in claude.iter().flat_map(|agent| agent.env.iter()) {
                driver = driver.with_env(key, value);
            }
            registry.insert(Arc::new(driver));
        }

        if settings.is_enabled(ProviderKind::Codex) {
            let codex = settings.agents.get("codex");
            let mut driver = codex::CodexDriver::with_program(
                codex
                    .and_then(|agent| agent.program.clone())
                    .unwrap_or_else(|| "codex".to_string()),
            );
            for (key, value) in codex.iter().flat_map(|agent| agent.env.iter()) {
                driver = driver.with_env(key, value);
            }
            if codex.and_then(|agent| agent.transport.as_deref()) == Some("exec") {
                driver = driver.with_exec();
            }
            registry.insert(Arc::new(driver));
        }

        // Every agent reached over ACP, in the same shape.
        for base in acp::AcpDriver::all() {
            let Some(provider) = ProviderKind::parse(base.id()) else {
                continue;
            };
            if !settings.is_enabled(provider) {
                continue;
            }
            let configured = settings.agents.get(base.id());
            let mut driver = match configured.and_then(|agent| agent.program.clone()) {
                Some(program) => base.with_program(program),
                None => base,
            };
            for (key, value) in configured.iter().flat_map(|agent| agent.env.iter()) {
                driver = driver.with_env(key, value);
            }
            registry.insert(Arc::new(driver));
        }

        // What the user installed from the ACP registry, after Ginka's own
        // and never in the place of one.
        for (id, agent) in &settings.acp_agents {
            if Self::with_defaults().get(id).is_none() {
                registry.insert(Arc::new(acp::AcpDriver::from_registry(id, agent)));
            }
        }

        registry
    }

    /// Add a driver, replacing any with the same id.
    ///
    /// Replacing rather than appending is what lets a test point the `claude`
    /// id at a fake agent binary without the real one shadowing it. A
    /// replacement keeps its predecessor's place, so the offering order does
    /// not depend on which drivers were overridden.
    pub fn insert(&mut self, driver: Arc<dyn AgentDriver>) {
        match self
            .drivers
            .iter_mut()
            .find(|existing| existing.id() == driver.id())
        {
            Some(existing) => *existing = driver,
            None => self.drivers.push(driver),
        }
    }

    /// The driver with this id.
    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentDriver>> {
        self.drivers
            .iter()
            .find(|driver| driver.id() == id)
            .cloned()
    }

    /// Every id, in offering order.
    pub fn ids(&self) -> Vec<&'static str> {
        self.drivers.iter().map(|driver| driver.id()).collect()
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::with_defaults()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::provider::ProviderKind;

    #[test]
    fn the_default_registry_offers_claude_first() {
        let registry = Registry::with_defaults();
        assert_eq!(registry.ids().first(), Some(&"claude"));
        assert!(registry.get("claude").is_some());
        assert!(registry.get("codex").is_some());
        assert!(registry.get("nonesuch").is_none());
    }

    #[test]
    fn disabled_providers_are_absent_from_the_registry() {
        let mut settings = crate::settings::DaemonSettings::default();
        settings.set_enabled(ProviderKind::Codex, false);
        settings.set_enabled(ProviderKind::Gemini, false);
        let registry = Registry::from_settings(&settings);
        assert_eq!(
            registry.ids(),
            vec![
                "claude", "opencode", "copilot", "grok", "kimi", "qwen", "ginka"
            ]
        );
        assert!(registry.get("codex").is_none());
        assert!(registry.get("gemini").is_none());

        settings.set_enabled(ProviderKind::Codex, true);
        assert_eq!(
            Registry::from_settings(&settings).ids(),
            vec![
                "claude", "codex", "opencode", "copilot", "grok", "kimi", "qwen", "ginka"
            ]
        );
    }

    #[test]
    fn inserting_an_id_that_exists_replaces_it() {
        // A test points `claude` at a fake agent; the real driver must not
        // still be there to answer first.
        let mut registry = Registry::with_defaults();
        let before = registry.ids().len();
        registry.insert(Arc::new(claude::ClaudeDriver::with_program("/bin/echo")));
        assert_eq!(registry.ids().len(), before);
        assert_eq!(registry.ids().first(), Some(&"claude"), "in its own place");
        assert_eq!(
            registry.get("claude").unwrap().probe_command().program,
            "/bin/echo"
        );
    }

    #[test]
    fn a_configured_binary_is_what_gets_started() {
        // A version-managed install, a wrapper script, or -- in the tests -- a
        // scripted stand-in.
        let mut settings = crate::settings::DaemonSettings::default();
        settings.agents.insert(
            "claude".to_string(),
            crate::settings::AgentSettings {
                transport: None,
                program: Some("/opt/ginka/claude".to_string()),
                env: [(
                    "ANTHROPIC_BASE_URL".to_string(),
                    "http://gateway".to_string(),
                )]
                .into_iter()
                .collect(),
            },
        );
        let registry = Registry::from_settings(&settings);
        let command = registry
            .get("claude")
            .unwrap()
            .start_command(&SessionSpec::new("/tmp/wt", "hello"));
        assert_eq!(command.program, "/opt/ginka/claude");
        assert_eq!(
            command.env,
            vec![(
                "ANTHROPIC_BASE_URL".to_string(),
                "http://gateway".to_string()
            )]
        );
        assert_eq!(
            registry
                .get("codex")
                .unwrap()
                .start_command(&SessionSpec::new("/tmp/wt", "x"))
                .program,
            "codex",
            "an agent with no override keeps its default"
        );
    }

    #[test]
    fn an_override_for_an_agent_this_build_does_not_have_is_ignored() {
        // A settings file outlives the build that reads it.
        let mut settings = crate::settings::DaemonSettings::default();
        settings.agents.insert(
            "telepath".to_string(),
            crate::settings::AgentSettings::default(),
        );
        let registry = Registry::from_settings(&settings);
        assert_eq!(
            registry.ids(),
            vec![
                "claude", "codex", "gemini", "opencode", "copilot", "grok", "kimi", "qwen", "ginka"
            ]
        );
    }

    #[test]
    fn an_installed_registry_agent_is_offered_after_the_ones_ginka_ships() {
        let mut settings = crate::settings::DaemonSettings::default();
        let installed = crate::settings::AcpAgentSettings {
            name: "Junie".into(),
            version: "1.2.3".into(),
            program: "/acp/junie".into(),
            args: vec!["--acp=true".into()],
            env: [("A".to_string(), "1".to_string())].into(),
            remembers: false,
        };
        settings
            .acp_agents
            .insert("junie".into(), installed.clone());
        // Never in the place of one of Ginka's own, even one switched off.
        settings.acp_agents.insert("gemini".into(), installed);
        settings.set_enabled(ProviderKind::Gemini, false);
        let registry = Registry::from_settings(&settings);
        assert_eq!(registry.ids().last(), Some(&"junie"));
        assert!(registry.get("gemini").is_none());

        let junie = registry.get("junie").unwrap();
        assert_eq!(junie.display_name(), "Junie");
        assert_eq!(junie.release(), Some("1.2.3"));
        assert!(!junie.remembers());
        let command = junie.start_command(&SessionSpec::new("/tmp/wt", "hello"));
        assert_eq!(command, settings.acp_agents["junie"].command());
    }

    #[test]
    fn a_state_that_understood_nothing_is_distinguishable_from_a_quiet_session() {
        let quiet = ParseState::default();
        assert!(
            !quiet.understood_nothing(),
            "no output is not a format change"
        );
        let changed = ParseState {
            unrecognized: 12,
            ..ParseState::default()
        };
        assert!(changed.understood_nothing());
    }
}

// ---------------------------------------------------------------------------
// Session policy: what happens to a message typed while a turn is running, and
// what a change of options costs. Shared by every driver, so it lives beside
// the trait rather than inside one (`docs/roadmap.md` §3.3 N1, N2).

/// Where a session is in its lifecycle, as far as dispatch is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// The process is starting or the handshake is not finished.
    Connecting,
    /// Connected with no turn running.
    Idle,
    /// A turn is in flight.
    Turn,
}

/// What should happen to a message the user just submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// Empty input; nothing to do.
    Nothing,
    /// Open a new turn with this text.
    StartTurn(String),
    /// Inject into the turn already running.
    Steer(String),
    /// Held until the current turn settles; visible above the composer.
    Queued,
}

/// The composer's dispatch policy for one session.
///
/// Holding the queue here rather than in a view keeps "what happens to this
/// message" testable, and keeps the answer identical in the UI, the CLI and
/// anything else that drives a session.
#[derive(Debug, Default, Clone)]
pub struct FollowUps {
    pending: Vec<String>,
}

impl FollowUps {
    /// Decide what to do with a submitted message.
    ///
    /// `supports_steer` is the *transport's* answer, asked of the live
    /// session: the same provider can support it on one release and not the
    /// next, so it is a parameter rather than a property of the provider.
    pub fn submit(&mut self, message: &str, phase: SessionPhase, supports_steer: bool) -> Dispatch {
        let message = message.trim();
        if message.is_empty() {
            return Dispatch::Nothing;
        }
        match phase {
            SessionPhase::Idle => Dispatch::StartTurn(message.to_string()),
            SessionPhase::Turn if supports_steer => Dispatch::Steer(message.to_string()),
            // Still connecting, or a transport with no way in: hold it where
            // the user can still see it.
            SessionPhase::Connecting | SessionPhase::Turn => {
                self.pending.push(message.to_string());
                Dispatch::Queued
            }
        }
    }

    /// The transport took the steered message; there is nothing left to hold.
    pub fn steer_accepted(&mut self) {}

    /// The transport refused the steered message. It goes to the front of the
    /// queue — ahead of anything typed after it — rather than being lost.
    pub fn steer_rejected(&mut self, message: &str) {
        let message = message.trim();
        if !message.is_empty() {
            self.pending.insert(0, message.to_string());
        }
    }

    /// Called when a turn settles. Everything held opens one turn together:
    /// two follow-ups typed during one turn are one thought, and splitting
    /// them into two turns makes the agent answer the first without the
    /// second.
    pub fn turn_finished(&mut self) -> Option<Dispatch> {
        if self.pending.is_empty() {
            return None;
        }
        let joined = std::mem::take(&mut self.pending).join("\n\n");
        Some(Dispatch::StartTurn(joined))
    }

    /// What the composer shows as still waiting.
    pub fn pending(&self) -> &[String] {
        &self.pending
    }
}

/// One running agent session.
pub trait AgentSession {
    /// Whether a message can be injected into the turn already running.
    fn supports_steer(&self) -> bool;

    /// Inject a message into the running turn. The outcome is asynchronous:
    /// the transport answers with a steer-accepted or steer-rejected event.
    fn steer(&mut self, message: &str) -> Result<()>;

    /// Try to apply new options without restarting, answering whether the
    /// transport managed it.
    fn apply_options(&mut self, options: &SessionOptions) -> Result<OptionOutcome>;

    /// Stop the current turn. Whether the process survives is the driver's
    /// business, not the caller's.
    fn cancel(&mut self) -> Result<()>;
}

/// The questions in a vendor's request — Claude's `AskUserQuestion` input or
/// Codex's `requestUserInput` params, which share a shape: each a `question`
/// with an optional `header`, `options` of `label` and `description`, and
/// `multiSelect` where several picks are allowed. Anything malformed is
/// skipped rather than refusing the whole request.
pub fn questions_in(value: Option<&serde_json::Value>) -> Vec<ginka_protocol::question::Question> {
    use ginka_protocol::question::{Choice, Question};
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    value
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|question| {
            Some(Question {
                header: text(question, "header").filter(|header| !header.is_empty()),
                question: text(question, "question")?,
                options: question
                    .get("options")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|option| {
                        Some(Choice {
                            label: text(option, "label")?,
                            description: text(option, "description")
                                .filter(|description| !description.is_empty()),
                        })
                    })
                    .collect(),
                multi_select: question
                    .get("multiSelect")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// Apply an option change to a running session, updating `current` when the
/// session took it.
///
/// The access mode never reaches the driver: loosening or tightening what an
/// already-running agent may touch deserves a fresh session even where the
/// transport would accept the change on its next turn.
pub fn apply_session_options(
    session: &mut dyn AgentSession,
    current: &mut SessionOptions,
    next: SessionOptions,
) -> Result<OptionOutcome> {
    if !next.differs_from(current) {
        return Ok(OptionOutcome::Absorbed);
    }
    if SessionOptions::forces_restart(current, &next) {
        return Ok(OptionOutcome::RestartRequired);
    }
    let outcome = session.apply_options(&next)?;
    if outcome.absorbed() {
        *current = next;
    }
    Ok(outcome)
}
