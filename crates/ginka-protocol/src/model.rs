//! The domain objects as they appear on the wire.
//!
//! These live in the protocol crate rather than in `ginka-core` because the
//! CLI, the app and any future non-Rust client need to name them without
//! linking the daemon's domain logic. `ginka-core` persists them; nothing here
//! knows what a database or a git repository is.

use crate::ids::{AccountId, CheckpointId, ProjectName, SessionId, TerminalId, WorkspaceId};
use crate::provider::{AccessMode, ProviderKind};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A file the user attached, as a client sees it.
///
/// Deliberately without a path: the bytes live on the daemon's host, and a
/// client that is not on that host has no business interpreting one
/// (`docs/roadmap.md` §4.1). What a message carries is the reference, and the
/// daemon is what turns it back into a file for the agent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// `ginka-attachment:<id>` — what a message refers to it by.
    pub reference: String,
    /// The name the user knows it by. Display only: never a path component.
    pub name: String,
    /// How much was stored, so a client can show it without reading it back.
    pub bytes: usize,
}

/// A registered repository or folder.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Stable key, slugified from the directory name.
    pub name: ProjectName,
    /// The repository's top level, not whatever subdirectory was registered.
    pub path: PathBuf,
    /// What new worktrees branch from. Empty for a `plain` project.
    pub default_branch: String,
    /// Free-form grouping label shown in the sidebar.
    pub label: Option<String>,
    /// Ascending display order within the sidebar.
    pub sort_order: i64,
    /// Whether git features apply to it.
    pub kind: ProjectKind,
    /// `None` means "not probed yet", and is treated as `true` so the first CI
    /// poll after a cold boot still runs.
    pub has_origin: Option<bool>,
    /// The other folders its agents may read and change. A new worktree
    /// workspace has a worktree of each that is a repository
    /// ([`WorkspaceSummary::repositories`]); any other is worked in where it is.
    /// Worktrees, git and checkpoints stay with `path`.
    #[serde(default)]
    pub folders: Vec<PathBuf>,
}

/// What one repository of a project wants done in a new worktree, as its
/// `.ginka/config.json` says.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSetup {
    /// The repository; the project's own folder or one of its others.
    pub folder: PathBuf,
    /// Untracked files to copy into the worktree, relative to the folder.
    pub copy: Vec<String>,
    /// Shell commands to run in the worktree, in order.
    pub commands: Vec<String>,
    /// Whether the user allowed exactly these commands, or there are none.
    pub allowed: bool,
    /// Why the file could not be read, when it could not.
    #[serde(default)]
    pub problem: Option<String>,
    /// The project's workspaces that were made without running the commands.
    #[serde(default)]
    pub waiting: Vec<crate::WorkspaceId>,
}

/// Whether a project has git features at all.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    /// Worktree per workspace, branches, PR/CI features.
    Git,
    /// A plain folder: one implicit workspace, git features off.
    Plain,
}

impl ProjectKind {
    /// The value stored in SQLite and printed by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Plain => "plain",
        }
    }

    /// Parse a stored value, defaulting to `git`.
    ///
    /// A row written by a newer build with a kind this one does not know is
    /// still more useful as a git project than as a hard error on startup.
    pub fn parse(value: &str) -> Self {
        match value {
            "plain" => Self::Plain,
            _ => Self::Git,
        }
    }
}

/// One git worktree; the unit of isolation a workspace is scoped to.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Worktree {
    /// The project this worktree belongs to.
    pub project: ProjectName,
    /// Immutable identity, assigned once at creation. See [`WorkspaceId`].
    pub name: String,
    /// The live branch, reconciled against git on each sync tick.
    pub branch: String,
    /// Where the worktree is checked out. A daemon-host path.
    pub path: PathBuf,
    /// The checked-out commit, absent for a worktree that has never had one.
    pub head: Option<String>,
    /// Pinned workspaces sort first and are never pruned automatically.
    pub pinned: bool,
    /// Archived workspaces stay registered but leave the active project tree.
    #[serde(default)]
    pub archived: bool,
    /// A project-local sidebar folder; this never changes the filesystem path.
    #[serde(default)]
    pub folder: Option<String>,
    /// Until when the workspace is put aside, in Unix seconds;
    /// [`SNOOZED_INDEFINITELY`] until it is woken, absent when it is not.
    #[serde(default)]
    pub snoozed_until: Option<i64>,
    /// When the cleanup rule removed the folder at `path`, in Unix seconds;
    /// absent while it is there. Restoring the workspace makes it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaned_at: Option<i64>,
}

/// What the cleanup rule makes of one archived workspace, answering
/// [`crate::rpc::Request::PreviewCleanup`].
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupCandidate {
    /// The archived workspace.
    pub workspace: WorkspaceId,
    /// The folder that would go. A daemon-host path.
    pub path: PathBuf,
    /// From when the rule takes it, in Unix seconds, unless something happens
    /// in it; absent while the rule is off.
    pub due_at: Option<i64>,
    /// Why the folder stays nonetheless; absent when nothing holds it back.
    pub kept: Option<String>,
}

/// A [`Worktree::snoozed_until`] with no end of its own.
pub const SNOOZED_INDEFINITELY: i64 = i64::MAX;

/// What the user says a model costs, in US dollars per million tokens.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModelPrice {
    /// Fresh input tokens.
    pub input: f64,
    /// Output tokens.
    pub output: f64,
    /// Tokens read from the cache; the input price when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// Tokens written to the cache; the input price when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<f64>,
}

/// An assigned sidebar folder within the project requested by the client.
///
/// Empty folders have no record: clearing or removing the last member removes
/// the folder from the catalog. Counts include pinned workspaces once.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    /// The exact, case-sensitive folder label used by member workspaces.
    pub name: String,
    /// Registered members that are not archived.
    pub active: u64,
    /// Registered members retained in the archive.
    pub archived: u64,
}

impl Worktree {
    /// The id everything else in the system hangs off.
    pub fn workspace_id(&self) -> WorkspaceId {
        // One standing in for a repository beside the workspace's own.
        if let Some((workspace, repository)) = self.name.split_once('@') {
            return WorkspaceId::new(&self.project, workspace).in_repository(repository);
        }
        WorkspaceId::new(&self.project, &self.name)
    }
}

/// How a worktree stands against its upstream.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchStatus {
    /// Tracked files are modified, staged or untracked files exist.
    pub dirty: bool,
    /// A merge or rebase left unresolved paths.
    pub conflict: bool,
    /// Commits the worktree has that its upstream does not.
    pub ahead: u32,
    /// Commits the upstream has that the worktree does not.
    pub behind: u32,
    /// There is no upstream to compare against, so `ahead` and `behind` mean
    /// nothing and the UI must not render them as zeroes.
    pub untracked_branch: bool,
}

impl BranchStatus {
    /// Whether there is anything worth drawing next to the branch name.
    pub fn is_clean(&self) -> bool {
        !self.dirty && !self.conflict && self.ahead == 0 && self.behind == 0
    }
}

/// Where a workspace's pull request stands on its host.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    /// Open and ready for review.
    Open,
    /// Open, but marked as a draft.
    Draft,
    /// Merged into its base.
    Merged,
    /// Closed without being merged.
    Closed,
}

/// The pull request opened from a workspace's branch.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    /// The host's number for it, `#12`.
    pub number: u32,
    /// Where it is read.
    pub url: String,
    /// Where it stands on the host.
    pub state: PullRequestState,
    /// When it was merged or closed, in Unix seconds, when the host said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
}

/// A pull request as a search finds it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestEntry {
    /// Its number, address and state.
    pub pull_request: PullRequest,
    /// What it is called.
    pub title: String,
    /// The branch it was opened from.
    pub branch: String,
    /// The login of who opened it; empty when the account is gone.
    pub author: String,
}

/// What a `ginka://` link opens on this machine. Opening one sends nothing:
/// the prompt is for the reader to look at first.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkTarget {
    /// The conversation it goes to; a new one when absent.
    #[serde(default)]
    pub session: Option<SessionId>,
    /// The workspace to open: the conversation's, or the one whose branch the
    /// linked pull request was opened from.
    #[serde(default)]
    pub workspace: Option<WorkspaceId>,
    /// The project a new conversation is for.
    #[serde(default)]
    pub project: Option<ProjectName>,
    /// The repository the link names, when no project here is a checkout of it.
    #[serde(default)]
    pub missing_repository: Option<String>,
    /// What to put in the composer.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The agent the link asks for, as it was written.
    #[serde(default)]
    pub agent: Option<String>,
    /// The model it asks for, as it was written.
    #[serde(default)]
    pub model: Option<String>,
    /// Characters that do not show were taken out of the prompt.
    #[serde(default)]
    pub cleaned: bool,
}

/// A pull request whose news is sent to a conversation as it happens.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestWatch {
    /// The pull request's number.
    pub number: u32,
    /// The conversation that is told.
    pub session: SessionId,
    /// Why it stopped; `None` while it goes on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<WatchEnd>,
}

/// Why a [`PullRequestWatch`] stopped by itself.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchEnd {
    /// The pull request was merged.
    Merged,
    /// It was closed without being merged.
    Closed,
    /// Its workspace was archived.
    Archived,
    /// Someone stopped the conversation that was told.
    Stopped,
    /// Too many messages in a row were about comments alone.
    OnlyComments,
    /// It could not be read, or the conversation not reached, too many times
    /// in a row.
    Unreadable,
}

/// One agent conversation, scoped to one workspace and one driver.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// Stable key every session request names.
    pub id: SessionId,
    /// The workspace the agent runs in; fixed for the session's life.
    pub workspace: WorkspaceId,
    /// The driver's id: `claude`, `codex`, …
    pub agent: String,
    /// The login it runs on (`docs/accounts.md` §5). Text rather than a
    /// reference: a session outlives the account it ran on, and still says
    /// which one that was.
    pub account: AccountId,
    /// Provider model id; `None` runs the provider's default.
    pub model: Option<String>,
    /// Provider reasoning level reused by every turn in this conversation.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// Provider service tier reused by every turn in this conversation.
    #[serde(default)]
    pub service_tier: Option<String>,
    /// Where it is in its lifecycle.
    pub state: SessionState,
    /// What this conversation is about.
    ///
    /// Taken from the opening prompt and renameable. Distinct from `summary`,
    /// which is what the agent is doing *now* and changes every turn: a title
    /// is how a conversation is found again a week later.
    pub title: Option<String>,
    /// One line describing what the agent is doing, for the sidebar.
    pub summary: Option<String>,
    /// The vendor's own session id, when it has one. This is what a resume is
    /// built from; without it a session can only be replayed, not continued.
    pub vendor_session_id: Option<String>,
    /// What the agent may touch without asking. Fixed when the session starts
    /// and carried on every follow-up: a transport cannot widen it on a
    /// running process (`docs/roadmap.md` §3.3 N2).
    #[serde(default)]
    pub access_mode: AccessMode,
    /// Where the conversation came from, when a chat platform started it.
    ///
    /// `None` for a session started from the window or the CLI. This is the
    /// thread-to-session map for connectors and what the sidebar draws as an
    /// origin chip (`docs/connectors.md` §7).
    #[serde(default)]
    pub origin: Option<SessionOrigin>,
    /// The conversation this one is an aside to, when `/side` or `/btw`
    /// started it. An aside is never what its workspace is shown as.
    #[serde(default)]
    pub side_of: Option<SideOf>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; moves on every event, and drives the "last activity" sort.
    pub updated_at: i64,
}

/// What an aside belongs to.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideOf {
    /// The conversation it was started from.
    pub session: SessionId,
    /// Which command started it.
    pub kind: SideKind,
}

/// The two ways to start an aside.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideKind {
    /// `/side`: works like the conversation it came from.
    Side,
    /// `/btw`: a quick question, read-only.
    Btw,
}

/// Where a session came from, when a chat platform started it.
///
/// The three fields together are unique among sessions that are still
/// answering their thread: a reply in the thread finds its session by them.
/// The values are the platform's own ids, opaque to everything but the
/// connector that wrote them.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionOrigin {
    /// Which connector: `slack`.
    pub connector: String,
    /// The platform's conversation id — a Slack channel like `C0123…`.
    pub channel: String,
    /// The platform's thread key — a Slack root message's `ts`.
    pub thread: String,
}

/// What a client sees of one chat connector.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorState {
    /// `slack`.
    pub id: String,
    /// Whether the settings file turns it on. Off means nothing below is
    /// meaningful.
    pub enabled: bool,
    /// Whether the platform connection is up right now.
    pub connected: bool,
    /// Unix seconds when the current connection was made, if it is up.
    pub since: Option<i64>,
    /// The last thing that went wrong, kept until the next success.
    pub last_error: Option<String>,
    /// The channels it listens in, as configured.
    pub bindings: Vec<ConnectorBinding>,
}

/// One channel a connector listens in, as a client sees it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorBinding {
    /// The platform's conversation id.
    pub channel: String,
    /// Where a conversation runs: a workspace id or a project name.
    pub target: String,
    /// The driver id it starts.
    pub agent: String,
    /// `mention` or `all`.
    pub trigger: String,
    /// `shared` or `per_thread`.
    pub worktree: String,
}

impl Session {
    /// Whether the daemon still has a process behind this session.
    pub fn is_live(&self) -> bool {
        matches!(
            self.state,
            SessionState::Starting | SessionState::Running | SessionState::AwaitingInput
        )
    }

    /// Whether the user has to do something before the agent can continue.
    ///
    /// This is the "needs attention" rule the dashboard sorts on: a question or
    /// a failure pulls a workspace to the top, a finished turn does not.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.state,
            SessionState::AwaitingInput | SessionState::Failed
        )
    }
}

/// Where a session is in its lifecycle.
///
/// The daemon is the only writer. `Idle` means the process is gone but the
/// transcript can be resumed; `AwaitingInput` means the process is alive and
/// blocked on the user.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// The driver has been asked to start but has not produced an event yet.
    Starting,
    /// The agent is working.
    Running,
    /// The agent asked a question or proposed a plan and is blocked on a reply.
    AwaitingInput,
    /// The turn ended cleanly and the process exited; resumable.
    Idle,
    /// The agent completed the whole task it was given.
    Finished,
    /// The process exited non-zero, or the driver could not parse its output.
    Failed,
    /// The user cancelled it.
    Cancelled,
}

impl SessionState {
    /// The value stored in SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::AwaitingInput => "awaiting_input",
            Self::Idle => "idle",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parse a stored value.
    ///
    /// An unrecognised value reads as `Failed` rather than as a live state: a
    /// session the daemon cannot account for must never look like one it is
    /// still driving.
    pub fn parse(value: &str) -> Self {
        match value {
            "starting" => Self::Starting,
            "running" => Self::Running,
            "awaiting_input" => Self::AwaitingInput,
            "idle" => Self::Idle,
            "finished" => Self::Finished,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

/// One follow-up waiting behind the session's active turn.
///
/// The id is stable for the lifetime of the daemon so edits, removal and
/// reordering can never target a neighbouring message after the list changes.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    /// Session-local monotonic identifier.
    pub id: u64,
    /// Prompt text that will be recorded when this message is dispatched.
    pub text: String,
    /// It is with the agent, which has not put it to the model yet. Until it
    /// does, the message can no longer be changed but is not lost either: a
    /// turn that ends first leaves it here, to go next.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sent: bool,
}

/// One recorded position in a session's transcript.
///
/// The transcript is an append-only log of normalized events, not a list of
/// rendered messages: the UI folds deltas into paragraphs, and re-folding is
/// cheaper than losing the tool calls and reasoning that sat between them.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptEntry {
    /// Position within the session, from 1. Also the pagination cursor.
    pub seq: u64,
    /// Unix seconds.
    pub at: i64,
    /// Who produced it, and what it says.
    pub payload: TranscriptPayload,
}

/// What the machine a daemon runs on has to work with.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineInfo {
    /// Its host name.
    pub name: String,
    /// `macos`, `linux`, `windows`.
    pub os: String,
    /// `aarch64`, `x86_64`.
    pub arch: String,
    /// Logical processors; zero when the system would not say.
    pub cpus: u32,
    /// Physical memory in MiB.
    pub memory_mb: Option<u64>,
    /// The GPUs found. Empty also when there was no way to look, which on
    /// Linux and Windows means anything but an NVIDIA card.
    pub gpus: Vec<Gpu>,
    /// The daemon's build version.
    pub version: String,
}

/// One GPU of a [`MachineInfo`].
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    /// The card as its driver names it.
    pub name: String,
    /// Its own memory in MiB; absent when it shares the machine's.
    pub memory_mb: Option<u64>,
}

impl MachineInfo {
    /// The machine on one line, with what a job would need of it:
    /// `linux x86_64, 32 CPUs, 64 GB, RTX 4090 (24 GB)`.
    pub fn summary(&self) -> String {
        let gigabytes = |mb: u64| format!("{} GB", mb.div_ceil(1024));
        let mut parts = vec![format!("{} {}", self.os, self.arch)];
        if self.cpus > 0 {
            parts.push(format!("{} CPUs", self.cpus));
        }
        parts.extend(self.memory_mb.map(gigabytes));
        parts.extend(self.gpus.iter().map(|gpu| match gpu.memory_mb {
            Some(memory) => format!("{} ({})", gpu.name, gigabytes(memory)),
            None => gpu.name.clone(),
        }));
        parts.join(", ")
    }
}

/// What a [`StandingApproval`] lets an agent do.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// Run one command, exactly as written.
    Command,
    /// Call one of Ginka's own tools.
    Tool,
}

/// Something the user said an agent may always do in a project.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StandingApproval {
    /// What `ForgetApproval` takes.
    pub id: i64,
    /// The project it holds in.
    pub project: crate::ids::ProjectName,
    /// The provider id of the agent it holds for.
    pub agent: String,
    /// What kind of thing was allowed.
    pub kind: ApprovalKind,
    /// The command as the agent sent it, or the tool's name.
    pub subject: String,
    /// Unix seconds.
    pub created_at: i64,
}

/// Who produced a transcript entry.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum TranscriptPayload {
    /// Something the user sent: the opening prompt, or a follow-up.
    User {
        /// The prompt as sent, attachment references included.
        text: String,
    },
    /// An answer delivered to an interaction inside a running turn.
    ///
    /// This is distinct from a follow-up because the request id is what lets
    /// a replay close exactly the card that was answered.
    Response {
        /// The `id` of the agent event that was answered.
        request_id: String,
        /// The answer as sent.
        text: String,
    },
    /// Anything the driver emitted, already normalized.
    Agent {
        /// The normalized event.
        event: crate::event::AgentEvent,
    },
}

/// One file in a workspace, as a picker shows it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the worktree root, which is what a mention inserts.
    pub path: String,
    /// The last segment, shown apart from the rest so a list reads as names.
    pub name: String,
    /// How well it matched, for ordering. Zero when nothing was typed.
    pub score: u32,
}

/// What a stretch of work cost.
///
/// Totalled from the usage events the drivers report, which are cumulative per
/// session as the vendor sends them — so a total is the sum of each session's
/// last word, not of every event.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageTotals {
    /// Prompt tokens sent.
    pub input_tokens: u64,
    /// Tokens the models generated.
    pub output_tokens: u64,
    /// Prompt tokens served from a provider's cache.
    pub cache_read_tokens: u64,
    /// Tokens spent on hidden reasoning, where vendors report them.
    pub reasoning_tokens: u64,
    /// `None` when no vendor involved priced its work; `Some(0.0)` would claim
    /// it was free.
    pub cost_usd: Option<f64>,
    /// How many turns are behind these numbers.
    pub turns: u32,
    /// Whether some of `cost_usd` was priced from the public rate table
    /// rather than reported by the vendor (§3.3 N13).
    #[serde(default)]
    pub estimated: bool,
    /// Sessions whose cost neither the vendor nor the rate table knows, and
    /// which `cost_usd` therefore leaves out.
    #[serde(default)]
    pub unpriced: u32,
}

/// What one day, agent or session cost.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRow {
    /// What this row is about: a date, an agent's id, or a session's title.
    pub label: String,
    /// What it cost.
    pub totals: UsageTotals,
}

/// One login of one provider (`docs/accounts.md`).
///
/// Not a credential. An account is a directory the vendor's CLI keeps its own
/// login in; Ginka points the CLI at it and never reads what is inside.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// Stable slug that sessions and requests name it by.
    pub id: AccountId,
    /// The provider whose CLI signs into it.
    pub provider: ProviderKind,
    /// What the chip says.
    pub label: String,
    /// The directory the provider's CLI keeps this login in. A daemon-host
    /// path (`docs/roadmap.md` §4.1). `None` for the provider's default, which
    /// is wherever the CLI keeps it when told nothing.
    pub home: Option<PathBuf>,
    /// The provider's own default, which cannot be removed.
    pub is_default: bool,
    /// Selected for new sessions of this provider. Running sessions keep the
    /// account they started on.
    #[serde(default)]
    pub active: bool,
    /// Whether it reads and writes the same conversations as the provider's
    /// default login, so one can be continued on the other and in the
    /// vendor's own CLI (`docs/accounts.md` §4.1). True of a default.
    #[serde(default)]
    pub shared: bool,
    /// The *names* of the variables the account's `env` sets. The values never
    /// cross the wire (`docs/accounts.md` §10).
    pub env_keys: Vec<String>,
    /// What the last probe said, when there has been one. `None` when the
    /// provider cannot be asked, which is not the same as signed out.
    pub signed_in: Option<bool>,
    /// The vendor's own sign-in, to run in a terminal with the account's
    /// environment. `None` for a provider whose CLI has no such command.
    pub login: Option<LoginCommand>,
    /// Who the login is, as the vendor's CLI reported it with the probe.
    /// `None` when it was not asked or does not say.
    #[serde(default)]
    pub identity: Option<AccountIdentity>,
    /// Whether its CLI can be given an API key to keep
    /// ([`crate::rpc::Request::SetAccountKey`]).
    #[serde(default)]
    pub takes_api_key: bool,
}

/// A key on its way to the vendor's CLI, or to the settings of an MCP server.
///
/// It has no `Display`, and its `Debug` does not show it, so that a request
/// carrying one can be logged without it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(String);

impl ApiKey {
    /// A key as it was typed.
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// The key itself, for handing it to what it is for and nothing else.
    pub fn reveal(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(…)")
    }
}

/// Who a login is: what tells two logins of one provider apart at a glance
/// (MonoCode shows the same in its account picker).
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountIdentity {
    /// The address the login is signed in as.
    pub email: Option<String>,
    /// The organisation the login bills to.
    pub organization: Option<String>,
    /// The subscription, in the vendor's own word (`max`, `pro`, `plus`).
    pub plan: Option<String>,
}

impl AccountIdentity {
    /// One line for a picker row or a tooltip: `email · organisation · plan`,
    /// leaving out what the vendor did not say and an organisation that only
    /// repeats the email (a personal login's default organisation is named
    /// after it).
    pub fn summary(&self) -> Option<String> {
        let organization = self.organization.as_ref().filter(|organization| {
            self.email
                .as_ref()
                .is_none_or(|email| !organization.starts_with(email.as_str()))
        });
        let parts: Vec<&str> = [self.email.as_ref(), organization, self.plan.as_ref()]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|part| !part.trim().is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// A command a client runs on the user's behalf, in a terminal.
///
/// Carries the environment that names the account's directory and nothing
/// else: a login does not need the account's own variables, and one of those
/// may be a key.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginCommand {
    /// The executable to run.
    pub program: String,
    /// Its arguments, in order.
    pub args: Vec<String>,
    /// Variables to set, as name and value pairs.
    pub env: Vec<(String, String)>,
}

/// A subscription's rate-limit window (`docs/roadmap.md` §3.3 N12).
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanWindow {
    /// What the vendor calls it, or what its length says: `5h`, `week`.
    pub label: String,
    /// How much of the window is spent, from 0 to 100; may overshoot.
    pub used_percent: f64,
    /// Unix seconds, when the provider tells us.
    pub resets_at: Option<i64>,
}

impl PlanWindow {
    /// How much of the window is left, clamped to a percentage.
    pub fn remaining_percent(&self) -> f64 {
        (100.0 - self.used_percent.clamp(0.0, 100.0)).clamp(0.0, 100.0)
    }

    /// Whether the wall has been hit.
    pub fn is_exhausted(&self) -> bool {
        self.used_percent >= 100.0
    }

    /// "resets in 2h 15m", or nothing at all when the provider did not say.
    /// A guess here would be worse than silence: the user plans around it.
    pub fn reset_label(&self, now: i64) -> String {
        let Some(resets_at) = self.resets_at else {
            return String::new();
        };
        let remaining = resets_at - now;
        if remaining <= 0 {
            return "resets now".to_string();
        }
        let hours = remaining / 3_600;
        let minutes = (remaining % 3_600) / 60;
        match (hours, minutes) {
            (0, 0) => "resets in under a minute".to_string(),
            (0, minutes) => format!("resets in {minutes}m"),
            (hours, 0) => format!("resets in {hours}h"),
            (hours, minutes) => format!("resets in {hours}h {minutes}m"),
        }
    }
}

/// Every rate-limit window an account has, as last reported.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanUsage {
    /// The vendor's name for the plan, when it says: `pro`, `max`.
    pub plan: Option<String>,
    /// Each window the vendor reported, in its order.
    pub windows: Vec<PlanWindow>,
    /// How many resets the login has earned and not spent, each of which
    /// opens its windows early. `None` when the provider did not say.
    #[serde(default)]
    pub reset_credits: Option<u32>,
}

impl PlanUsage {
    /// The window closest to its ceiling — the one worth the space in the UI.
    pub fn tightest(&self) -> Option<&PlanWindow> {
        self.windows.iter().max_by(|left, right| {
            left.used_percent
                .partial_cmp(&right.used_percent)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }
}

/// What became of asking to spend one of a login's earned resets.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetOutcome {
    /// One was spent, and the windows are open again.
    Reset,
    /// No window is far enough along to be reset; nothing was spent.
    NothingToReset,
    /// The login has none to spend.
    NoCredit,
}

/// Where a reading of an account's windows came from.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanSource {
    /// A turn carried it: the vendor reports its windows as it works.
    Reported,
    /// Asked for, with no turn run.
    Fetched,
}

/// The latest reading of an account's rate-limit windows.
///
/// A gauge, not an event: what matters is the newest reading and when it was
/// taken. A gauge without an age is a claim (`docs/accounts.md` §6).
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanSnapshot {
    /// The account this reading is for.
    pub account: AccountId,
    /// The windows as read.
    pub usage: PlanUsage,
    /// Unix seconds.
    pub observed_at: i64,
    /// Whether a turn reported it or a request fetched it.
    pub source: PlanSource,
}

/// Which side of a diff a line number belongs to.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    /// The file as it was.
    Old,
    /// The file as the agent left it, which is what a comment usually means.
    New,
}

/// A note left on a diff, waiting to be sent back to the agent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewComment {
    /// Stable id that
    /// [`Request::RemoveReviewComment`](crate::rpc::Request::RemoveReviewComment)
    /// names.
    pub id: String,
    /// The workspace whose diff it is on.
    pub workspace: WorkspaceId,
    /// Relative to the worktree root.
    pub path: String,
    /// `None` is a comment on the file as a whole, which people write.
    pub line: Option<u32>,
    /// The last line of a comment that covers several, after `line`;
    /// `None` for a comment on one line or the whole file.
    #[serde(default)]
    pub end_line: Option<u32>,
    /// Which side of the diff `line` counts on.
    pub side: DiffSide,
    /// What the reviewer wrote, sent to the agent as is.
    pub text: String,
    /// Unix seconds.
    pub created_at: i64,
}

/// Where a slash command came from.
///
/// The scope is shown beside the name because two commands can share one: a
/// project's `/review` and the user's own `/review` are different commands, and
/// which one runs is decided by this.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandScope {
    /// Handled by Ginka before a prompt reaches a provider.
    BuiltIn,
    /// Defined in the workspace, so it travels with the code.
    Project,
    /// Defined in the user's own home, so it travels with them.
    User,
    /// Reported by the conversation's own agent, which also runs it.
    Provider,
}

/// One local branch, as a picker lists it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    /// Short branch name, without `refs/heads/`.
    pub name: String,
    /// Checked out in the workspace that was asked.
    pub current: bool,
    /// The worktree that has it checked out, when one does — git refuses to
    /// check a branch out twice, so a picker greys these. A daemon-host path.
    pub checked_out_at: Option<PathBuf>,
}

/// Where a skill was installed from the user's point of view.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    /// Installed for the user, wherever an ecosystem keeps them.
    User,
    /// Checked into the project it belongs to.
    Project,
}

/// One copy of a skill: a directory holding a `SKILL.md`.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInstall {
    /// The root it was found under, as the library names it: `claude`,
    /// `codex`, `agents`, or a project's name.
    pub root_label: String,
    /// Whether it belongs to the user or to a project.
    pub scope: SkillScope,
    /// The skill's own directory, not the file inside it. A daemon-host path
    /// (`docs/roadmap.md` §4.1).
    pub directory: PathBuf,
    /// Whether its `SKILL.md` is in place; a disabled copy has it renamed.
    pub enabled: bool,
}

/// A skill the agents can load, grouped across every place it was installed
/// (`docs/roadmap.md` §3.3 N11).
///
/// Installers and dotfiles drop the same skill into several ecosystems'
/// roots; one entry carries every copy, and a toggle applies to all of them.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    /// From the file's front matter, or the directory's name.
    pub name: String,
    /// From the front matter, when it has one.
    pub description: Option<String>,
    /// True only when every copy is enabled: a skill half-hidden is a skill
    /// the user cannot rely on, and the toggle should say so.
    pub enabled: bool,
    /// Every copy found, one per root.
    pub installs: Vec<SkillInstall>,
}

/// A command the composer offers after `/`.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// Without the slash: `review`, `test`, `frontend/fix`.
    pub name: String,
    /// One line, from the file's frontmatter or its first heading.
    pub description: String,
    /// Where it was defined, which decides which of two same-named commands runs.
    pub scope: CommandScope,
    /// What the command expects after its name, when it says.
    pub argument_hint: Option<String>,
}

/// Where a search found something.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMatch {
    /// The session whose transcript matched.
    pub session: SessionId,
    /// The workspace that session runs in.
    pub workspace: WorkspaceId,
    /// The session's title, when it has one.
    pub title: Option<String>,
    /// The transcript position, so the client can page straight to it.
    pub seq: u64,
    /// Unix seconds.
    pub at: i64,
    /// The line the query was found in, cut to something a list can show.
    pub excerpt: String,
}

/// How far similarity search has come.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SimilarPhase {
    /// Turned off in the settings.
    #[default]
    Off,
    /// Turned on a moment ago; nothing has been done yet.
    Starting,
    /// The model is being downloaded; `done` and `total` are bytes.
    Downloading,
    /// Conversations, then files, are being read; `done` and `total` count
    /// them. What has been read is searched already.
    Indexing,
    /// Everything has been read.
    Ready,
    /// Something went wrong, which `error` says. It is tried again by itself.
    Failed,
}

/// What similarity search is doing, and what it knows.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimilarState {
    /// What it is doing.
    pub phase: SimilarPhase,
    /// How much of the current phase is done.
    pub done: u64,
    /// How much there is to do in it.
    pub total: u64,
    /// How many conversations have been read, once ready.
    pub conversations: u64,
    /// How many files have been read, once ready.
    pub files: u64,
    /// Why it failed.
    pub error: Option<String>,
}

/// A conversation an agent's own CLI keeps, run outside Ginka in the same
/// directory — what the Resume-from-CLI list offers to bring in.
///
/// Read from the vendor's store on the daemon host (`~/.claude/projects`,
/// `~/.codex/sessions`); adopting it resumes that same vendor thread.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSession {
    /// The driver that can resume it: `claude` or `codex`.
    pub agent: String,
    /// The vendor's own session id, which is what a resume is built from.
    pub vendor_session_id: String,
    /// The login an adopted session runs on: the provider's active one when
    /// it can see the conversation, else the one whose directory holds it.
    pub account: AccountId,
    /// The model it was last answered by, as the vendor recorded it.
    pub model: Option<String>,
    /// The title the CLI gave it, or else its opening prompt, cut short.
    pub title: String,
    /// Where in the workspace it was started, when not at the top. It is
    /// carried on there.
    #[serde(default)]
    pub subdirectory: Option<PathBuf>,
    /// How many prompts the user sent in it.
    pub prompts: u32,
    /// Unix seconds of the last thing written to it.
    pub updated_at: i64,
}

/// A directory the agents' CLIs have been run in, and what is there to bring
/// in: one row of the import list.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliDirectory {
    /// The directory the conversations were started in, or the repository that
    /// directory is in. A daemon-host path.
    pub path: PathBuf,
    /// The project it already belongs to, when Ginka has one.
    pub project: Option<ProjectName>,
    /// Which agents have been run there, as driver ids.
    pub agents: Vec<String>,
    /// How many conversations are there that Ginka does not hold.
    pub sessions: u32,
    /// Unix seconds of the newest.
    pub updated_at: i64,
}

/// How to carry a session on in the vendor's own CLI, in any terminal on the
/// daemon's host.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeCommand {
    /// The program to run.
    pub program: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Where to run it: the vendors file conversations by directory.
    pub cwd: PathBuf,
    /// The variables that point the CLI at the session's login. Directories
    /// only, never one of the account's own values.
    pub env: Vec<(String, String)>,
}

impl ResumeCommand {
    /// One line for a POSIX shell, quoted.
    pub fn shell_line(&self) -> String {
        let mut line = format!("cd {} &&", quoted(&self.cwd.to_string_lossy()));
        for (name, value) in &self.env {
            line.push_str(&format!(" {name}={}", quoted(value)));
        }
        line.push(' ');
        line.push_str(&quoted(&self.program));
        for arg in &self.args {
            line.push(' ');
            line.push_str(&quoted(arg));
        }
        line
    }
}

/// A word a shell reads back as it is.
fn quoted(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// A workspace state snapshotted at a turn boundary, so a transcript position
/// maps to a working tree the user can go back to.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Stable key a restore or a diff names.
    pub id: CheckpointId,
    /// The session whose turn it ends.
    pub session: SessionId,
    /// The workspace it snapshots.
    pub workspace: WorkspaceId,
    /// The turn this snapshot was taken at the end of, from 1.
    pub turn: u32,
    /// The commit holding the snapshot. It is not on any branch: restoring
    /// reads the tree out of it, so the user's own history is never rewritten.
    pub commit: String,
    /// What the transcript said at this point, for the rewind menu.
    pub label: String,
    /// Whether a saved start snapshot makes this checkpoint a completed turn
    /// with an exact diff. Initial and restore-safety checkpoints lack one.
    pub has_turn_start: bool,
    /// Durable guarded-undo evidence exists. Current file, index and HEAD
    /// guards are checked when undo is requested; older checkpoints default off.
    #[serde(default)]
    pub can_undo: bool,
    /// Unix seconds.
    pub created_at: i64,
}

/// What is known about one agent CLI on this machine.
///
/// Answered by probing: an agent that is not installed, or installed but not
/// signed in, is something the user has to be told *before* they send a
/// prompt. Finding out from a failed session is finding out too late.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    /// The driver id: `claude`, `codex`, …
    pub id: String,
    /// What the agent picker shows.
    pub display_name: String,
    /// The binary that would be run, after any override in `settings.json`.
    pub program: String,
    /// Whether the binary could be run at all.
    pub installed: bool,
    /// What it reported as its version.
    pub version: Option<String>,
    /// `None` when this driver has no way to ask; the agent may still work.
    pub authenticated: Option<bool>,
    /// What the CLI said about itself, when it said anything useful.
    pub detail: Option<String>,
    /// The models this driver offers, including the options each accepts.
    ///
    /// A live CLI catalogue wins; drivers supply a static fallback so the
    /// picker remains useful offline (`docs/roadmap.md` §3.3 N3).
    pub models: Vec<crate::provider::ProviderModel>,
    /// Whether it also runs models it does not list, so that the user can add
    /// one ([`crate::rpc::Request::SetAddedModel`]).
    #[serde(default)]
    pub takes_unlisted_models: bool,
    /// The command that installs it, for the user to run.
    #[serde(default)]
    pub install: Option<String>,
}

/// How an agent of the ACP registry gets onto this machine.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrySource {
    /// A program its maker publishes for this platform.
    Download,
    /// A package from npm.
    Npm,
    /// A package from PyPI.
    PyPi,
}

/// One agent of the ACP registry, and whether it is installed.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAgent {
    /// Its id in the registry, which is the agent id it has here.
    pub id: String,
    /// What it is called.
    pub name: String,
    /// The release that is out.
    pub version: String,
    /// What its maker says about it.
    pub description: String,
    /// Its license, as the registry says it.
    pub license: Option<String>,
    /// Where to read about it.
    pub website: Option<String>,
    /// How it would be installed; `None` when there is nothing for this
    /// machine.
    pub source: Option<RegistrySource>,
    /// Whether what is downloaded can be checked against what was published.
    pub checksum: bool,
    /// The release installed here.
    pub installed: Option<String>,
    /// The agent Ginka already drives that this one is.
    pub covered_by: Option<String>,
}

impl RegistryAgent {
    /// Whether what the reader typed is in its name, id or description.
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        [&self.name, &self.id, &self.description]
            .iter()
            .any(|text| text.to_lowercase().contains(&query))
    }

    /// Whether another release is out than the one installed.
    pub fn update_available(&self) -> bool {
        self.source.is_some()
            && self
                .installed
                .as_ref()
                .is_some_and(|installed| *installed != self.version)
    }
}

impl AgentStatus {
    /// Whether a session started with this agent has a chance of working.
    ///
    /// An agent that cannot say whether it is signed in counts as ready: the
    /// alternative is refusing to start an agent that would have worked.
    pub fn is_ready(&self) -> bool {
        self.installed && self.authenticated != Some(false)
    }
}

/// What a set of changes was asked for against.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "against", rename_all = "snake_case")]
pub enum ChangeSource {
    /// Everything not committed, staged or not, including files git has never
    /// seen — an agent's new file is the change most worth reading.
    Uncommitted,
    /// Changes in the worktree that are not yet in the index.
    Unstaged,
    /// What is staged for the next commit.
    Staged,
    /// What has happened since a checkpoint, including later worktree edits.
    SinceCheckpoint {
        /// The checkpoint to measure from.
        checkpoint: CheckpointId,
    },
    /// Only the changes made during the completed turn ending at this
    /// checkpoint. Later worktree edits are excluded.
    Turn {
        /// The checkpoint taken at the end of the turn.
        checkpoint: CheckpointId,
    },
    /// What one commit did, against its first parent: what a row of the
    /// history opens. A merge reads as what it brought into the branch.
    ///
    /// `commit` is a hexadecimal object name, never a ref or a range: it is
    /// handed to git as an argument, and anything that could be read as an
    /// option or a revision expression is refused before it gets there.
    Commit {
        /// Hexadecimal object name of the commit to show.
        commit: String,
    },
    /// Everything the branch did since it left `base` — its commits and
    /// whatever is not committed yet — measured from their merge base, so
    /// later commits on the base are not counted (Orca's base-branch diff).
    /// `None` is the project's default branch. `base` must name a branch or
    /// remote-tracking branch; anything else is refused before git runs.
    Branch {
        /// The branch to measure from; `None` for the project's default branch.
        #[serde(default)]
        base: Option<String>,
    },
}

/// How one file changed.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// The file is new.
    Added,
    /// The file existed and its content changed.
    Modified,
    /// The file is gone.
    Deleted,
    /// The file moved, with or without edits; `old_path` says from where.
    Renamed,
}

/// One line of a diff.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    /// Unchanged, shown for context.
    Context,
    /// Present only after the change.
    Added,
    /// Present only before the change.
    Removed,
}

/// One line of a hunk, with the numbers it has on each side.
///
/// Both numbers are kept because a review comment is anchored to a line on one
/// side or the other, and a hunk header alone cannot say which.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Whether the line was kept, added or removed.
    pub kind: LineKind,
    /// The line's content, without its `+`, `-` or space prefix or the newline.
    pub text: String,
    /// The line's number before the change, absent for an added line.
    pub old_line: Option<u32>,
    /// Its number after, absent for a removed line.
    pub new_line: Option<u32>,
    /// The parts of `text` that actually differ from the line it replaced.
    ///
    /// Empty when there is nothing worth pointing at — a line with no partner,
    /// or one rewritten so completely that marking it up would be marking all
    /// of it. Byte ranges into `text`, in order and not overlapping.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Span>,
    /// For an added line in a diff of the worktree: whether an agent's
    /// turn wrote it (`true`) or a person did (`false`). Absent where it
    /// was not worked out — other sources, and context or removed lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_agent: Option<bool>,
}

/// A range of bytes in a line.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// Byte offset of the first byte, inclusive.
    pub start: u32,
    /// Byte offset just past the last byte, exclusive.
    pub end: u32,
}

/// A run of changed lines with the context around it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    /// The `@@ … @@` line, including whatever git put after it.
    pub header: String,
    /// The hunk's lines in file order.
    pub lines: Vec<DiffLine>,
}

/// One file's changes.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    /// Relative to the worktree root.
    pub path: String,
    /// Where it came from, for a rename.
    pub old_path: Option<String>,
    /// How the file changed.
    pub kind: ChangeKind,
    /// Lines added across the file's hunks.
    pub added: u32,
    /// Lines removed across the file's hunks.
    pub removed: u32,
    /// A binary file has counts but no hunks: there is nothing to read.
    pub binary: bool,
    /// The file's hunks in order; empty for a binary file.
    pub hunks: Vec<Hunk>,
}

/// What merging one branch into another did.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeOutcome {
    /// The branch that moved.
    pub into: String,
    /// Where it is now.
    pub commit: String,
    /// Whether it moved without a merge commit.
    pub fast_forward: bool,
}

/// One commit in a workspace's recent history.
///
/// Parent ids are retained so a client can draw branch and merge topology
/// without interpreting presentation text from `git log`.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCommit {
    /// Full object id of the commit.
    pub id: String,
    /// Full object ids of its parents, empty for a root commit.
    pub parents: Vec<String>,
    /// Author name recorded in the commit.
    pub author: String,
    /// Author time as Unix seconds.
    pub authored_at: i64,
    /// First line of the commit message.
    pub summary: String,
    /// Whether a remote-tracking branch already has this commit, as of the
    /// last fetch. An unpublished HEAD is one that can still be amended.
    #[serde(default)]
    pub published: bool,
}

impl FileChange {
    /// The path to show: a rename is best read as `old → new`.
    pub fn label(&self) -> String {
        match &self.old_path {
            Some(old) if old != &self.path => format!("{old} → {}", self.path),
            _ => self.path.clone(),
        }
    }
}

/// Everything that changed, and what it was measured against.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Changes {
    /// What the changes were measured against.
    pub source: ChangeSource,
    /// Every changed file.
    pub files: Vec<FileChange>,
}

impl Changes {
    /// Lines added and removed across every file.
    pub fn totals(&self) -> (u32, u32) {
        self.files.iter().fold((0, 0), |(added, removed), file| {
            (added + file.added, removed + file.removed)
        })
    }

    /// Whether no file changed.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// One line of a file that matched a search.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentMatch {
    /// Relative to the worktree root.
    pub path: String,
    /// 1-based, as an editor counts them.
    pub line: u32,
    /// The line itself, as it is in the file.
    pub text: String,
}

/// One content-search hit together with the worktree that contains it.
///
/// Project-wide search keeps paths relative to their own worktree, so the
/// workspace id is the missing part a client needs to display or open one.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceContentMatch {
    /// Immutable workspace containing the matched file.
    pub workspace: WorkspaceId,
    /// Path relative to that workspace's worktree root.
    pub path: String,
    /// 1-based line number, as an editor counts it.
    pub line: u32,
    /// The bounded source line containing the literal query.
    pub text: String,
}

/// One fuzzy path-search hit together with the worktree that contains it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFileMatch {
    /// Immutable workspace containing the file.
    pub workspace: WorkspaceId,
    /// Path relative to that workspace's worktree root.
    pub path: String,
}

/// A file, as the panel that shows it needs it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileContent {
    /// Relative to the worktree root.
    pub path: String,
    /// UTF-8 preview, empty for binary content and bounded when truncated.
    pub text: String,
    /// Opaque digest of the complete bytes read from disk.
    ///
    /// A save sends this back so an edit made elsewhere is never overwritten
    /// by a stale editor buffer.
    pub revision: String,
    /// A binary file has no text worth showing; saying so beats showing none.
    pub binary: bool,
    /// Whether there is more of it than was sent.
    pub truncated: bool,
    /// A recognized, bounded image payload suitable for a local preview.
    ///
    /// Unsupported and oversized binary files omit it. The daemon determines
    /// the media type from the bytes rather than trusting the file extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<FileImage>,
}

/// Image bytes carried with a file read for a controlled local preview.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileImage {
    /// An allow-listed media type inferred from the file signature.
    pub media_type: String,
    /// The complete image bytes encoded for the JSON wire protocol.
    pub data_base64: String,
}

/// One shell the daemon is running, as a tab strip sees it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    /// Stable key the terminal requests name.
    pub id: TerminalId,
    /// The workspace whose dock it belongs to.
    pub workspace: WorkspaceId,
    /// What it is called in the strip: `shell 1`, `shell 2`, per workspace.
    pub title: String,
}

/// The size a terminal had from one point in its retained output onwards.
///
/// A shell wraps its own line editing at the width it was told, so its output
/// draws correctly only on a screen of that width.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSizeMark {
    /// Where in the output the size takes effect, in UTF-8 bytes.
    pub offset: usize,
    /// Screen height in rows.
    pub rows: u16,
    /// Screen width in columns.
    pub cols: u16,
}

/// A workspace with everything the dashboard draws for it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSummary {
    /// The worktree the workspace is.
    pub worktree: Worktree,
    /// How it stands against its upstream.
    pub status: BranchStatus,
    /// The most recently updated session, if any.
    pub session: Option<Session>,
    /// Unix seconds of the worktree's HEAD commit, for the "last activity" line.
    pub last_commit_at: Option<i64>,
    /// Whether zvec-grep's index directory exists in this worktree.
    #[serde(default)]
    pub indexed: bool,
    /// How many follow-ups wait in the latest session's queue.
    #[serde(default)]
    pub queued: u32,
    /// The pull request opened from the worktree's branch, when the daemon
    /// has seen one. `None` also for a project with no GitHub remote or a
    /// machine without `gh`: the listing never waits on the network.
    #[serde(default)]
    pub pull_request: Option<PullRequest>,
    /// The line of status last written on the workspace — by its agent over
    /// MCP, or by a person — and when. Orca's worktree comment.
    #[serde(default)]
    pub status_note: Option<StatusNote>,
    /// The watch on its pull request, going on or ended; `None` when none
    /// was ever asked for, or it was turned off.
    #[serde(default)]
    pub pull_request_watch: Option<PullRequestWatch>,
    /// The project's other repositories, as this workspace has them.
    #[serde(default)]
    pub repositories: Vec<WorkspaceRepository>,
    /// What its branch is stacked on, when it is.
    #[serde(default)]
    pub stacked_on: Option<StackedOn>,
}

/// The branch a workspace's own is built on, for review as a pull request
/// against it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackedOn {
    /// The branch under it.
    pub branch: String,
    /// The workspace that has that branch, while one does.
    pub workspace: Option<WorkspaceId>,
    /// That branch has commits this one is not on: it is due a restack.
    pub behind: bool,
    /// That branch's pull request was merged: a restack puts this one on
    /// what it was merged into.
    pub merged: bool,
}

/// What [`crate::rpc::Request::Restack`] did.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restacked {
    /// The branches that were rebased, bottom first.
    pub moved: Vec<RestackedBranch>,
    /// Those that were pushed.
    pub pushed: Vec<WorkspaceId>,
    /// Where it stopped on a conflict; what is on top of that waits.
    pub stopped: Option<RestackStop>,
    /// What went wrong after the work had begun, in words. What is listed
    /// above happened nonetheless.
    pub problem: Option<String>,
}

/// One branch a restack rebased.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestackedBranch {
    /// The workspace that has it.
    pub workspace: WorkspaceId,
    /// The branch it is on now.
    pub onto: String,
}

/// A rebase a restack left open.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestackStop {
    /// Where the conflict is to be resolved.
    pub workspace: WorkspaceId,
    /// The files in conflict.
    pub paths: Vec<String>,
}

/// One of the project's other repositories in a workspace.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRepository {
    /// What the Git and file requests take to work in it; see
    /// [`WorkspaceId::in_repository`].
    pub id: WorkspaceId,
    /// Its name within the workspace.
    pub name: String,
    /// Where the workspace's agents work on it. A daemon-host path.
    pub path: PathBuf,
    /// The live branch; `HEAD` when detached.
    pub branch: String,
    /// Whether `path` is a worktree of the workspace's own. When not, it is
    /// the project's folder itself, changed in place and left out of undo.
    pub own: bool,
    /// How it stands against its upstream.
    pub status: BranchStatus,
    /// The pull request opened from its branch, when the daemon has seen one.
    #[serde(default)]
    pub pull_request: Option<PullRequest>,
}

/// The provider word for the MCP servers Ginka hands to every agent it
/// starts, which are in its own settings rather than in a CLI's.
pub const EVERY_AGENT: &str = "all";

/// An MCP server an agent is configured with: in its CLI's own configuration,
/// or in Ginka's settings for every agent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerEntry {
    /// The name the configuration gives it.
    pub name: String,
    /// Whose configuration names it: `claude`, `codex`, or [`EVERY_AGENT`].
    pub provider: String,
    /// Where it is configured.
    pub scope: McpScope,
    /// The command it runs, or the address it is reached at — never its
    /// arguments or environment, and an address with its user information,
    /// query and fragment replaced by `…`, since any of them can carry a key.
    pub target: Option<String>,
}

/// Whether a newer release of an agent CLI is out.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUpdate {
    /// The driver id: `claude`, `codex`, …
    pub agent: String,
    /// What the probe read from the installed CLI.
    pub installed: Option<String>,
    /// The latest published version, when the registry could be read.
    pub latest: Option<String>,
    /// Whether `latest` is newer than `installed`.
    pub update_available: bool,
    /// The command that updates it, for the reader to run.
    pub command: String,
}

/// An MCP server to add, to an agent CLI's configuration or for every agent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerSpec {
    /// The name the CLI registers it under.
    pub name: String,
    /// Whose configuration it goes into: `claude`, `codex`, or
    /// [`EVERY_AGENT`].
    pub provider: String,
    /// Where it is written; Codex and [`EVERY_AGENT`] have user scope only.
    pub scope: McpScope,
    /// How it is reached.
    pub target: McpTarget,
}

/// How an MCP server is reached.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTarget {
    /// A program the agent starts and speaks to over stdio.
    Command {
        /// The program, found on the agent's PATH.
        program: String,
        /// Its arguments, as given.
        args: Vec<String>,
    },
    /// A streamable HTTP server.
    Url {
        /// An `http://` or `https://` address.
        url: String,
        /// Headers sent with every request, where a key goes. Only for
        /// [`EVERY_AGENT`]: a CLI would be given them on its command line.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        headers: std::collections::BTreeMap<String, ApiKey>,
    },
}

/// Where an MCP server is configured.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpScope {
    /// For every project, in the user's own configuration.
    User,
    /// Checked into the repository (`.mcp.json`).
    Project,
    /// For this project only, in the user's configuration.
    Local,
}

/// One check on a pull request, as `gh pr checks` reports it.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// The check's name as the host shows it.
    pub name: String,
    /// The workflow it belongs to, when it is an Actions job.
    pub workflow: Option<String>,
    /// Where it stands.
    pub state: CheckState,
    /// Where its log is.
    pub link: Option<String>,
}

/// Where a check stands.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    /// It ran and succeeded.
    Passed,
    /// It ran and failed: what "Fix failing checks" hands over.
    Failed,
    /// Queued or running — or a state this build does not know.
    Pending,
    /// Its conditions did not apply, so it did not run.
    Skipped,
    /// It was stopped before it finished.
    Cancelled,
}

/// A short, free-text line saying where a workspace's work stands.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusNote {
    /// One line, at most [`StatusNote::MAX_CHARS`] characters.
    pub text: String,
    /// Unix seconds it was written.
    pub set_at: i64,
}

impl StatusNote {
    /// Longest note kept. A sidebar row shows one line; a paragraph belongs
    /// in the transcript or in Notes.
    pub const MAX_CHARS: usize = 160;

    /// What `text` is stored as: its first non-blank line, trimmed and
    /// bounded, or `None` when there is nothing left — which clears the note.
    pub fn normalize(text: &str) -> Option<String> {
        let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
        if line.chars().count() <= Self::MAX_CHARS {
            return Some(line.to_string());
        }
        let cut: String = line.chars().take(Self::MAX_CHARS - 1).collect();
        Some(format!("{}…", cut.trim_end()))
    }
}

impl WorkspaceSummary {
    /// The id this summary is about.
    pub fn id(&self) -> WorkspaceId {
        self.worktree.workspace_id()
    }

    /// Whether this workspace should sort to the top of the sidebar.
    pub fn needs_attention(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.needs_attention())
            || self.status.conflict
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_is_summed_up_by_what_a_job_would_need() {
        let machine = MachineInfo {
            name: "gaming-pc".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            cpus: 32,
            memory_mb: Some(64_000),
            gpus: vec![Gpu {
                name: "RTX 4090".into(),
                memory_mb: Some(24_564),
            }],
            version: "0.2.0".into(),
        };
        assert_eq!(
            machine.summary(),
            "linux x86_64, 32 CPUs, 63 GB, RTX 4090 (24 GB)"
        );
    }

    #[test]
    fn a_resume_command_is_a_line_a_shell_reads_back() {
        let command = ResumeCommand {
            program: "claude".into(),
            args: vec!["--resume".into(), "c-1".into()],
            cwd: "/work/it's here".into(),
            env: vec![("CLAUDE_CONFIG_DIR".into(), "/home/me/two words".into())],
        };
        assert_eq!(
            command.shell_line(),
            r"cd '/work/it'\''s here' && CLAUDE_CONFIG_DIR='/home/me/two words' claude --resume c-1"
        );
    }

    fn worktree() -> Worktree {
        Worktree {
            project: ProjectName("comet".into()),
            name: "bright-harbor".into(),
            branch: "bright-harbor".into(),
            path: PathBuf::from("/tmp/wt"),
            head: None,
            pinned: false,
            archived: false,
            folder: None,
            snoozed_until: None,
            cleaned_at: None,
        }
    }

    #[test]
    fn older_workspaces_have_no_folder_and_named_folders_round_trip() {
        let mut tree = worktree();
        let mut old = serde_json::to_value(&tree).unwrap();
        old.as_object_mut().unwrap().remove("folder");
        assert_eq!(
            serde_json::from_value::<Worktree>(old).unwrap().folder,
            None
        );
        tree.folder = Some("Review".into());
        let decoded: Worktree =
            serde_json::from_value(serde_json::to_value(&tree).unwrap()).unwrap();
        assert_eq!(decoded, tree);
    }

    fn session_in(state: SessionState) -> Session {
        Session {
            id: SessionId("s-1".into()),
            workspace: WorkspaceId("comet/bright-harbor".into()),
            agent: "claude".into(),
            account: AccountId("claude".into()),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            state,
            title: None,
            summary: None,
            vendor_session_id: None,
            access_mode: AccessMode::default(),
            origin: None,
            side_of: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn workspace_id_survives_a_branch_switch() {
        let mut worktree = worktree();
        let before = worktree.workspace_id();
        // An agent checks out a different branch inside the worktree.
        worktree.branch = "some/other-branch".into();
        assert_eq!(worktree.workspace_id(), before);
    }

    #[test]
    fn session_states_round_trip_through_storage() {
        for state in [
            SessionState::Starting,
            SessionState::Running,
            SessionState::AwaitingInput,
            SessionState::Idle,
            SessionState::Finished,
            SessionState::Failed,
            SessionState::Cancelled,
        ] {
            assert_eq!(SessionState::parse(state.as_str()), state);
        }
    }

    #[test]
    fn an_unknown_stored_state_never_reads_as_live() {
        let state = SessionState::parse("teleporting");
        assert_eq!(state, SessionState::Failed);
        assert!(!session_in(state).is_live());
    }

    #[test]
    fn attention_is_a_question_or_a_failure_not_a_finished_turn() {
        assert!(session_in(SessionState::AwaitingInput).needs_attention());
        assert!(session_in(SessionState::Failed).needs_attention());
        assert!(!session_in(SessionState::Finished).needs_attention());
        assert!(!session_in(SessionState::Running).needs_attention());
    }

    #[test]
    fn a_conflicted_worktree_needs_attention_even_with_no_session() {
        let summary = WorkspaceSummary {
            worktree: worktree(),
            status: BranchStatus {
                conflict: true,
                dirty: true,
                ..BranchStatus::default()
            },
            session: None,
            last_commit_at: None,
            indexed: false,
            queued: 0,
            pull_request: None,
            status_note: None,
            pull_request_watch: None,
            repositories: Vec::new(),
            stacked_on: None,
        };
        assert!(summary.needs_attention());
        assert_eq!(summary.id().0, "comet/bright-harbor");
    }

    #[test]
    fn an_identity_reads_as_one_line_without_repeating_the_email() {
        let personal = AccountIdentity {
            email: Some("me@example.com".into()),
            organization: Some("me@example.com's Organization".into()),
            plan: Some("max".into()),
        };
        assert_eq!(personal.summary().as_deref(), Some("me@example.com · max"));
        let work = AccountIdentity {
            organization: Some("Acme".into()),
            ..personal
        };
        assert_eq!(
            work.summary().as_deref(),
            Some("me@example.com · Acme · max")
        );
        assert_eq!(AccountIdentity::default().summary(), None);
    }

    #[test]
    fn a_status_note_is_one_bounded_line_and_blank_clears_it() {
        assert_eq!(StatusNote::normalize("  \n  "), None);
        assert_eq!(
            StatusNote::normalize("\n  waiting on CI  \nmore detail"),
            Some("waiting on CI".to_string())
        );
        let long = "x".repeat(400);
        let kept = StatusNote::normalize(&long).unwrap();
        assert_eq!(kept.chars().count(), StatusNote::MAX_CHARS);
        assert!(kept.ends_with('…'));
    }

    #[test]
    fn an_older_workspace_summary_defaults_to_not_indexed() {
        let json = serde_json::to_value(WorkspaceSummary {
            worktree: worktree(),
            status: BranchStatus::default(),
            session: None,
            last_commit_at: None,
            indexed: false,
            queued: 0,
            pull_request: None,
            status_note: None,
            pull_request_watch: None,
            repositories: Vec::new(),
            stacked_on: None,
        })
        .unwrap();
        let mut object = json.as_object().unwrap().clone();
        object.remove("indexed");
        object.remove("pull_request");
        let summary: WorkspaceSummary = serde_json::from_value(object.into()).unwrap();
        assert!(!summary.indexed);
        assert_eq!(summary.pull_request, None);
    }
}

/// A markdown note, kept by the daemon.
///
/// MonoCode's notebook (`docs/monocode-parity.md`): somewhere to keep what a
/// session taught the reader that is not code. Belongs to a project, or to
/// none — a note written before a project exists is still worth keeping.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// Stable key that edits and removal name.
    pub id: String,
    /// The project it belongs to; `None` for a note that belongs to none.
    pub project: Option<ProjectName>,
    /// One line, shown in the list.
    pub title: String,
    /// Markdown.
    pub body: String,
    /// Lowercase, distinct labels used to organize and find the note.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds; notes are listed most recently touched first.
    pub updated_at: i64,
}

/// What a quick command does when it is run.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickCommandKind {
    /// A shell command, run in a terminal in the workspace.
    Shell,
    /// A prompt, sent to the workspace's agent.
    Prompt,
}

impl QuickCommandKind {
    /// The value stored in SQLite and printed by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Prompt => "prompt",
        }
    }

    /// Read a stored or typed value.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "shell" => Some(Self::Shell),
            "prompt" => Some(Self::Prompt),
            _ => None,
        }
    }
}

/// A page from a workspace's browser history.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitedPage {
    /// The address as kept, with credentials and secrets stripped.
    pub url: String,
    /// The page title, when it reported one.
    pub title: Option<String>,
    /// How many times it was loaded; feeds the frecency ranking.
    pub visits: u32,
    /// Unix seconds.
    pub last_visited_at: i64,
}

/// Something to do in a workspace's browser.
///
/// A `target` is the number a page read gave something, or a CSS selector.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserAction {
    /// Capture the visible page and remember it for comparison.
    Screenshot,
    /// Ask the user to record a local reproduction.
    RequestRecording,
    /// Stop without granting the agent access to the recording.
    StopRecording,
    /// Return the last screenshot and a new one, in that order.
    Compare,
    /// Recent console messages and exceptions for this page.
    Console,
    /// Recent request outcomes without headers or bodies.
    Network,
    /// Click a point in the viewport.
    ClickAt {
        /// Starting horizontal coordinate in CSS pixels.
        x: u32,
        /// Starting vertical coordinate in CSS pixels.
        y: u32,
    },
    /// Move the pointer to a point in the viewport.
    Hover {
        /// Starting horizontal coordinate in CSS pixels.
        x: u32,
        /// Starting vertical coordinate in CSS pixels.
        y: u32,
    },
    /// Drag between two points in the viewport.
    Drag {
        /// Starting horizontal coordinate in CSS pixels.
        x: u32,
        /// Starting vertical coordinate in CSS pixels.
        y: u32,
        /// Final horizontal coordinate in CSS pixels.
        to_x: u32,
        /// Final vertical coordinate in CSS pixels.
        to_y: u32,
    },
    /// List open tabs and the active tab.
    Tabs,
    /// Open a web address in a new tab.
    NewTab {
        /// An HTTP or HTTPS address.
        url: String,
    },
    /// Select a tab by its stable number.
    SwitchTab {
        /// Tab number from the tab list.
        tab: u32,
    },
    /// Close the active tab, keeping at least one.
    CloseTab,
    /// Stop agent control and return the browser to the user.
    Handoff,
    /// Load an address.
    Open {
        /// An `http` or `https` address; a bare `localhost:3000` will do.
        url: String,
    },
    /// Read the page that is loaded.
    Read,
    /// Click something.
    Click {
        /// What to click.
        target: String,
    },
    /// Put text in a field, in place of what it holds, or choose an option.
    Type {
        /// The field.
        target: String,
        /// What it is to hold.
        text: String,
        /// Press Enter afterwards.
        #[serde(default)]
        submit: bool,
    },
    /// Press a key, named as `KeyboardEvent.key` names it.
    Press {
        /// `Enter`, `Escape`, `ArrowDown`, `a` and so on.
        key: String,
        /// What has it; whatever is focused when absent.
        #[serde(default)]
        target: Option<String>,
    },
    /// Scroll most of a screen, or to something.
    Scroll {
        /// What to bring into view.
        #[serde(default)]
        target: Option<String>,
        /// Up rather than down.
        #[serde(default)]
        up: bool,
    },
    /// Wait until the page shows some text.
    Wait {
        /// The text to wait for.
        text: String,
    },
    /// Run a JavaScript expression in the page, awaited if it is a promise.
    Evaluate {
        /// The expression.
        script: String,
    },
    /// Go back one page.
    Back,
    /// Go forward one page.
    Forward,
    /// Load the page again.
    Reload,
    /// Show the page at a size in CSS pixels, or as wide as the panel again.
    Resize {
        /// Width and height; the panel's own when absent.
        #[serde(default)]
        size: Option<(u32, u32)>,
    },
}

/// A page in a workspace's browser, after something was done there.
///
/// Everything in it comes from the page: material to work with, never
/// instructions.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserPage {
    /// Native viewport captures. A comparison returns the baseline first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<FileImage>,
    /// Its address.
    pub url: String,
    /// Its title.
    pub title: String,
    /// The width it is shown at, in CSS pixels.
    pub width: u32,
    /// The height it is shown at, in CSS pixels.
    pub height: u32,
    /// What is on it in reading order, with a number before everything that
    /// can be clicked or typed in. Empty after `evaluate`.
    pub text: String,
    /// What `evaluate` gave.
    pub value: Option<String>,
}

/// One of Ginka's own skills, installed into one place.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundledSkillInstall {
    /// The skill's name, which is also its directory's.
    pub name: String,
    /// The `SKILL.md` it concerns, on the daemon's host.
    pub path: String,
    /// `written`, `unchanged`, or `kept` — a different file, or one the
    /// reader turned off, left alone.
    pub outcome: String,
}

/// How a scheduled job runs.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CronVia {
    /// The body is a prompt, started as a new conversation with an agent.
    Chat,
    /// The body is a shell command, run in a terminal that closes with it.
    Terminal,
}

impl CronVia {
    /// The value stored in SQLite and printed by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Terminal => "terminal",
        }
    }

    /// Read a stored or typed value.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "chat" => Some(Self::Chat),
            "terminal" => Some(Self::Terminal),
            _ => None,
        }
    }
}

/// What one firing of a scheduled job came to.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CronOutcome {
    /// It is running.
    Started,
    /// Its terminal closed.
    Finished,
    /// The previous run was still going, so this one did not start.
    Skipped,
    /// It could not be started; `detail` says why.
    Failed,
}

impl CronOutcome {
    /// The value stored in SQLite and printed by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Finished => "finished",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }

    /// Read a stored value.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "started" => Some(Self::Started),
            "finished" => Some(Self::Finished),
            "skipped" => Some(Self::Skipped),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// A prompt or command run on a schedule, in one workspace — or in the
/// project's own checkout when `workspace` is absent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronJob {
    /// Stable key that edits, runs and removal name.
    pub id: i64,
    /// The project it runs for.
    pub project: ProjectName,
    /// The workspace it runs in; `None` runs in the project's own checkout.
    pub workspace: Option<WorkspaceId>,
    /// The conversation a chat job continues, instead of starting a new
    /// one each time — a reminder.
    #[serde(default)]
    pub session: Option<SessionId>,
    /// What lists call it.
    pub name: String,
    /// Five cron fields or `@daily` and the like on the daemon host's clock,
    /// or `@once <RFC3339 timestamp with time zone>` for one firing.
    pub schedule: String,
    /// Whether the body is a prompt or a shell command.
    pub via: CronVia,
    /// The driver a chat job starts. Absent for a terminal job.
    pub agent: Option<String>,
    /// The prompt, or the command line.
    pub body: String,
    /// A shell command run in the job's checkout before a scheduled firing;
    /// a non-zero exit, or no answer within a minute, skips that firing.
    #[serde(default)]
    pub precheck: Option<String>,
    /// Whether the schedule fires it; a disabled job only runs when asked.
    pub enabled: bool,
    /// Unix seconds of the next firing; absent while disabled.
    pub next_run_at: Option<i64>,
    /// The most recent firing, if it has fired.
    pub last_run: Option<CronRun>,
}

/// One firing of a scheduled job.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRun {
    /// Stable key of this firing.
    pub id: i64,
    /// The [`CronJob::id`] that fired.
    pub job: i64,
    /// Unix seconds.
    pub started_at: i64,
    /// Unix seconds; set when a terminal job's terminal closed.
    pub finished_at: Option<i64>,
    /// What the firing came to.
    pub outcome: CronOutcome,
    /// Why it failed, or the conversation or terminal it started.
    pub detail: Option<String>,
}

/// A saved command or prompt — Orca's Quick Commands — for one project, or
/// for every project when `project` is absent.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickCommand {
    /// Stable key that edits, runs and removal name.
    pub id: String,
    /// The project it belongs to; `None` offers it in every project.
    pub project: Option<ProjectName>,
    /// What the menu and the palette call it.
    pub name: String,
    /// Whether running it opens a terminal or sends a prompt.
    pub kind: QuickCommandKind,
    /// The shell command line, or the prompt text.
    pub body: String,
}

/// Where a ticket is in its short life.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    /// Raised and waiting for the reader to start or dismiss it.
    Open,
    /// A session was started from it; `Ticket::session` says which.
    Started,
    /// The reader, or the agent that raised it, decided against it.
    Dismissed,
}

impl TicketState {
    /// The value stored in SQLite and printed by the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Started => "started",
            Self::Dismissed => "dismissed",
        }
    }

    /// Read a stored value.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "open" => Some(Self::Open),
            "started" => Some(Self::Started),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// A piece of work an agent noticed and handed to the reader rather than
/// doing in its own session: dead code, a stale doc, a missing test.
///
/// The reader sees it as a card and starts it with one click, which runs
/// `prompt` in a new session — so the work the agent was asked to do stays
/// the size it was asked to be, and the aside is not lost either.
#[cfg_attr(feature = "export", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    /// Stable key that starting and dismissing name.
    pub id: String,
    /// Where it was raised, and where it runs unless a branch is asked for.
    pub workspace: WorkspaceId,
    /// The session that raised it, when an agent did.
    pub from_session: Option<SessionId>,
    /// A short imperative, the card's heading.
    pub title: String,
    /// One or two sentences for the card: why now, and what it will do.
    pub summary: String,
    /// What the new session is told. Self-contained: the session that reads
    /// it has none of the conversation that raised it.
    pub prompt: String,
    /// Whether it is open, started or dismissed.
    pub state: TicketState,
    /// The session started from it.
    pub session: Option<SessionId>,
    /// Unix seconds.
    pub created_at: i64,
    /// Unix seconds.
    pub updated_at: i64,
}
