//! The `ginka` command.
//!
//! Everything the UI can do, this can do, because both speak the same daemon
//! protocol (`AGENTS.md` rule 3). Every subcommand here is one `Request`: the
//! CLI holds no state, opens no database and runs no git — it finds a daemon,
//! starting one if there is none, and asks.
//!
//! `--json` prints the protocol's own response instead of a table, which is
//! what makes the command line usable by an agent as well as by a person.

#![deny(missing_docs)]

// The CLI prints to a human too, so its own messages are translated. The
// protocol's shapes, printed by `--json`, are not: those are for programs.
rust_i18n::i18n!("../../locales", fallback = "en");

mod hosts;
mod mcp;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use ginka_client::{Client, Discovery};
use ginka_core::{Paths, project, settings};
use ginka_protocol::model::{
    Account, AgentStatus, ApiKey, ChangeSource, Changes, Checkpoint, ConnectorState, PlanSnapshot,
    Project, Session, SessionMatch, UsageRow, WorkspaceSummary,
};
use ginka_protocol::provider::ProviderKind;
use ginka_protocol::rpc::{Attempt, Request, Response};
use ginka_protocol::{AccountId, CheckpointId, ProjectName, SessionId, TerminalId, WorkspaceId};
use std::path::{Path, PathBuf};

/// The command line as parsed: global flags and the one request to make.
#[derive(Parser)]
#[command(
    name = "ginka",
    version,
    about = "IDE-agnostic coding-agent orchestrator"
)]
struct Cli {
    /// Print the daemon's own response as JSON instead of a table.
    #[arg(long, global = true)]
    json: bool,

    /// Ask the daemon on another machine, registered with `ginka host add`.
    /// Ids and paths are then that machine's.
    #[arg(long, global = true, value_name = "NAME")]
    host: Option<String>,

    /// What to do.
    #[command(subcommand)]
    command: Command,
}

/// Every top-level subcommand; each becomes one daemon request.
#[derive(Subcommand)]
enum Command {
    /// Report where Ginka keeps its state and whether that state is healthy.
    Doctor,
    /// Inspect and control the background daemon.
    #[command(subcommand)]
    Daemon(DaemonCommand),
    /// Register the other machines to work on, each reached over ssh.
    #[command(subcommand)]
    Host(hosts::HostCommand),
    /// Report what this machine has to work with: processors, memory, GPUs.
    Machine,
    /// Manage registered projects.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Manage workspaces, which are git worktrees.
    #[command(subcommand)]
    Workspace(WorkspaceCommand),
    /// What agents may always do in a project without asking.
    #[command(subcommand)]
    Approval(ApprovalCommand),
    /// Report which agent CLIs this machine has, and whether they are usable,
    /// and install others from the ACP registry.
    #[command(args_conflicts_with_subcommands = true)]
    Agents {
        #[command(subcommand)]
        command: Option<AgentsCommand>,
        /// Also ask npm whether a newer release of each is out, and print
        /// the command that updates it. Nothing is installed.
        #[arg(long)]
        check_updates: bool,
        /// Print the models of each, as `--model` and `--reasoning-effort` take
        /// them.
        #[arg(long, conflicts_with = "check_updates")]
        models: bool,
    },
    /// Manage logins: several per provider, each in a directory of its own.
    ///
    /// A session runs on one of them, and the usage report says what each
    /// one spent and how much of its rate-limit window is left.
    #[command(subcommand)]
    Account(AccountCommand),
    /// Start and steer agent sessions.
    #[command(subcommand)]
    Session(SessionCommand),
    /// Bring in the conversations the agents' own CLIs keep on this machine.
    ///
    /// Without a directory, lists every one they have been run in. With one,
    /// imports what is there — registering it as a project first when it is
    /// not one — so each conversation can be carried on from Ginka.
    Import {
        /// The directory the CLIs were run in.
        path: Option<PathBuf>,
        /// Import every directory listed.
        #[arg(long, conflicts_with = "path")]
        all: bool,
        /// Only conversations of the last this many days; 0 is all of them.
        #[arg(long, default_value_t = 30)]
        days: u32,
    },
    /// Follow and answer conversations in this terminal.
    Tui {
        /// The session to open, by id. The most recent one otherwise.
        session: Option<String>,
    },
    /// Store a file the daemon keeps, and print the reference a message
    /// refers to it by.
    ///
    /// Mention the reference in a prompt and the agent is handed the file's
    /// path: `ginka session send <id> "review $(ginka attach diff.patch)"`.
    Attach {
        /// The file to store.
        path: PathBuf,
    },
    /// Read a stored image as a data URL after the daemon verifies its format.
    AttachmentImage {
        /// The reference printed by `ginka attach`.
        reference: String,
    },
    /// List a workspace's files, best matches first.
    Files {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// What to look for. Any subsequence of a path will do.
        query: Option<String>,
        /// Maximum number of paths to return.
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Find conversations and files that mean something like a query, in every
    /// project, whatever words they use.
    ///
    /// A model on this machine compares them. It is off until
    /// `ginka settings set similar_search true`, which downloads it, some
    /// 150 MB. Without a query, says how far it has come.
    Similar {
        /// What to look for, as you would say it.
        query: Option<String>,
        /// Only one project, by name.
        #[arg(long)]
        project: Option<String>,
        /// Maximum hits of each kind; 5 otherwise.
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Ask the same question in several worktrees at once.
    ///
    /// One worktree per attempt, so the attempts cannot tread on each other,
    /// and the branches are `<prefix>-1`, `<prefix>-2`, …
    FanOut {
        /// The project to cut the worktrees in.
        project: String,
        /// What the branches are called.
        prefix: String,
        /// The prompt every attempt is given.
        prompt: String,
        /// One per attempt: a driver id, optionally `agent:model`. Repeats are
        /// how the same agent is asked twice.
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
        /// What to branch from. The project's default branch otherwise.
        #[arg(long)]
        base: Option<String>,
    },
    /// Find lines in a workspace's files.
    Search {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The text to look for. Taken literally, not as a pattern.
        query: String,
    },
    /// Print one of a workspace's files.
    Show {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
    },
    /// Open a workspace file in an editor on the daemon host.
    OpenEditor {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
        /// One-based line to focus when the editor supports it.
        #[arg(long)]
        line: Option<u32>,
    },
    /// Save an existing UTF-8 workspace file without overwriting a newer edit.
    Save {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
        /// The revision printed by `--json show`; protects concurrent edits.
        #[arg(long)]
        expected_revision: String,
        /// The complete replacement text. Read from stdin when omitted.
        #[arg(long)]
        text: Option<String>,
    },
    /// Use a workspace's browser in the Ginka window. Page reads and DOM actions
    /// print the resulting page. Other commands return images, logs or status.
    #[command(subcommand)]
    Browser(BrowserCommand),
    /// The skills the agents can load, and whether each is on.
    #[command(subcommand)]
    Skills(SkillsCommand),
    /// List the commands a workspace offers after `/`.
    Commands {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// The Slack connector: a bound channel starts an agent here, and the
    /// answer goes back to the thread (`docs/connectors.md`).
    #[command(subcommand)]
    Slack(SlackCommand),
    /// Report what the work has cost.
    Usage {
        /// How many days back to look.
        #[arg(long, default_value_t = 30)]
        days: u32,
        /// Count only this model; repeat it for several.
        #[arg(long = "model", value_name = "MODEL")]
        models: Vec<String>,
    },
    /// Show what has changed in a workspace.
    Changes {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Show what is staged for the next commit instead of everything.
        #[arg(long, conflicts_with_all = ["unstaged", "since", "turn"])]
        staged: bool,
        /// Show only edits that are not staged yet.
        #[arg(long, conflicts_with_all = ["since", "turn"])]
        unstaged: bool,
        /// Show what has happened since a checkpoint, by its id.
        #[arg(long, conflicts_with = "turn")]
        since: Option<String>,
        /// Show only what one completed turn changed, by its checkpoint id.
        #[arg(long, conflicts_with_all = ["staged", "unstaged", "since", "commit"])]
        turn: Option<String>,
        /// Show what one commit did, by the id `history` prints.
        #[arg(long, conflicts_with_all = ["since", "turn", "staged", "unstaged"])]
        commit: Option<String>,
        /// Show everything the branch did since it left BASE — its commits
        /// and uncommitted work. Without BASE, the project's default branch.
        #[arg(
            long,
            value_name = "BASE",
            num_args = 0..=1,
            default_missing_value = "",
            conflicts_with_all = ["since", "turn", "staged", "unstaged", "commit"]
        )]
        branch: Option<String>,
        /// Print the diff itself rather than a summary.
        #[arg(long)]
        patch: bool,
        /// Unchanged lines around each edit, up to 25.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(0..=25))]
        context: u8,
    },
    /// Show recent commits in a workspace, newest first.
    History {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Maximum commits to print.
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Leave comments on a diff and send them back to the agent.
    #[command(subcommand)]
    Review(ReviewCommand),
    /// Put a file into the next commit, or take it back out.
    Stage {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
        /// Take it back out instead of putting it in.
        #[arg(long)]
        undo: bool,
    },
    /// Put one exact diff hunk into the next commit, or take it back out.
    StageHunk {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
        /// Complete `@@` header printed by `changes --patch`.
        header: String,
        /// Take the hunk back out instead of putting it in.
        #[arg(long)]
        undo: bool,
    },
    /// Throw away one exact unstaged diff hunk.
    ///
    /// This cannot be undone through git. A stale hunk header is refused.
    RevertHunk {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
        /// Complete `@@` header printed by `changes --unstaged --patch`.
        header: String,
    },
    /// Throw away a file's uncommitted work.
    ///
    /// A file the agent created is deleted, which git cannot undo.
    Revert {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The path, relative to the worktree root.
        path: String,
    },
    /// Write a changed image's two sides to files, to look at side by side.
    ImageDiff {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The image, relative to the worktree root.
        path: String,
        /// Compare what is staged instead of everything uncommitted.
        #[arg(long, conflicts_with = "commit")]
        staged: bool,
        /// What one commit did to it, by the id `history` prints.
        #[arg(long)]
        commit: Option<String>,
        /// Where to write `before.*` and `after.*`; the current directory
        /// when omitted.
        #[arg(long)]
        out_dir: Option<std::path::PathBuf>,
    },
    /// The MCP servers Ginka hands to every agent, those Claude Code and Codex
    /// are configured with outside Ginka, and with `--workspace` that
    /// repository's own.
    McpServers {
        /// A workspace id: its repository's servers are listed too, and a
        /// project or local scope refers to its project.
        #[arg(long, global = true)]
        workspace: Option<String>,
        /// What to change. Lists the servers when omitted.
        #[command(subcommand)]
        action: Option<McpServersAction>,
    },
    /// The checks on the workspace branch's pull request; `--fix` hands
    /// the failing ones to an agent.
    Checks {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Send the failing checks to the workspace's latest conversation
        /// (or `--agent`) to fix.
        #[arg(long)]
        fix: bool,
        /// With `--fix`, start a new conversation on this agent instead.
        #[arg(long, requires = "fix")]
        agent: Option<String>,
    },
    /// Print a `ginka://` link: to a conversation, or to a prompt that whoever
    /// opens it reads in the composer and sends themselves.
    Link {
        /// Link to this conversation, which only this machine has.
        #[arg(long, required_unless_present = "prompt")]
        session: Option<String>,
        /// What to put in the composer, at most 8000 characters.
        #[arg(long)]
        prompt: Option<String>,
        /// Name this workspace's repository in it.
        #[arg(long, conflicts_with_all = ["project", "session"])]
        workspace: Option<String>,
        /// Name this project's repository in it.
        #[arg(long, conflicts_with = "session")]
        project: Option<String>,
        /// Ask for this agent.
        #[arg(long, conflicts_with = "session")]
        agent: Option<String>,
        /// Ask for this model.
        #[arg(long, conflicts_with = "session")]
        model: Option<String>,
    },
    /// Find a repository's pull requests by number, title, branch or author,
    /// read with `gh`. The newest without a query, open ones first.
    Prs {
        /// The workspace id, as shown by `workspace list`.
        #[arg(required_unless_present = "project", conflicts_with = "project")]
        workspace: Option<String>,
        /// Look in this project's repository instead.
        #[arg(long)]
        project: Option<String>,
        /// What to look for.
        #[arg(long, short)]
        query: Option<String>,
        /// At most this many.
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// Watch the pull request open from a workspace's branch, and send its
    /// conversation a message when checks fail or all pass, someone who can
    /// push reviews or comments, or it comes to conflict with its base.
    WatchPr {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Stop watching.
        #[arg(long)]
        off: bool,
        /// Tell this conversation instead of the workspace's latest one.
        #[arg(long, conflicts_with = "off")]
        session: Option<String>,
    },
    /// Build a change as a stack of branches, each reviewed against the one
    /// under it.
    #[command(subcommand)]
    Stack(StackCommand),
    /// Hand a stopped merge, rebase or cherry-pick's conflicts to an agent
    /// to resolve and finish.
    Resolve {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Start a new conversation on this agent instead of following up in
        /// the workspace's latest one.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Commit a workspace's work.
    Commit {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The commit message. Omit it with `--generate`.
        message: Option<String>,
        /// Commit only what is already staged.
        #[arg(long)]
        staged: bool,
        /// Commit complete contents of this literal file; repeat to select more.
        /// Preserves unrelated staged work.
        #[arg(long = "path", conflicts_with_all = ["staged", "amend", "fix_with_agent"])]
        paths: Vec<String>,
        /// If git or a hook refuses the commit, hand what it said, the
        /// staged files and the message to the workspace's agent to fix.
        #[arg(long, conflicts_with = "generate")]
        fix_with_agent: bool,
        /// Fold the work into the last commit instead of making a new one.
        /// Without a message the commit keeps its own. Refused once that
        /// commit has been pushed.
        #[arg(long, conflicts_with = "generate")]
        amend: bool,
        /// Have an agent write the message on its cheap tier, print it, and
        /// commit with it.
        #[arg(long)]
        generate: bool,
        /// Which agent writes it: claude, codex. The workspace's latest
        /// session's agent otherwise.
        #[arg(long, requires = "generate")]
        agent: Option<String>,
    },
    /// Push a workspace's branch, setting an upstream if it has none.
    Push {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Replace rewritten history on the remote (after an amend or a
        /// rebase), only if the remote is still what was last fetched.
        #[arg(long)]
        force_with_lease: bool,
    },
    /// Fetch and fast-forward a clean workspace branch from its upstream.
    Pull {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Bring a workspace branch level with its remote: publish it if it was
    /// never pushed, otherwise fast-forward, then push what is ahead.
    Sync {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Push a workspace's branch and open a pull request for it with `gh`,
    /// titled from its commits. Prints the pull request's address.
    Pr {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Open it as a draft.
        #[arg(long)]
        draft: bool,
        /// Have an agent write the title and description from the branch's
        /// commits and diff, instead of `gh --fill`.
        #[arg(long)]
        generate: bool,
        /// Which agent writes them: claude, codex. The workspace's latest
        /// session's agent otherwise.
        #[arg(long, requires = "generate")]
        agent: Option<String>,
    },
    /// Markdown notes, kept by the daemon.
    #[command(subcommand)]
    Notes(NotesCommand),
    /// Tickets: work an agent handed over, to start in its own session.
    #[command(subcommand)]
    Tickets(TicketsCommand),
    /// Saved shell commands and prompts, run in a workspace.
    #[command(subcommand)]
    Quick(QuickCommand),
    /// The daemon's settings: show them, or change one.
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// The daemon's terminals in a workspace: open one, type into it, read
    /// what it printed, close it.
    #[command(subcommand)]
    Terminal(TerminalCommand),
    /// Prompts and commands run on a cron schedule, on this machine's clock.
    #[command(subcommand)]
    Cron(CronCommand),
    /// Serve Ginka's operations to an agent over MCP, on stdin and stdout.
    ///
    /// Spawned by the agent, not by the user: the state stays in the daemon
    /// and this is a bridge to it.
    Mcp,
    /// Rewind a workspace to a saved state.
    #[command(subcommand)]
    Checkpoint(CheckpointCommand),
}

/// `ginka daemon …`.
#[derive(Subcommand)]
enum DaemonCommand {
    /// Report whether a daemon is running, and where.
    Status,
    /// Start a daemon if there is not one already.
    Start,
    /// Ask the running daemon to exit. Agents it is running are stopped.
    Stop,
    /// Carry a connection to this machine's daemon over stdin and stdout.
    ///
    /// What `--host` and the window run here over ssh. It starts the daemon
    /// if there is none, and is not meant to be typed.
    Stdio,
}

/// `ginka project …`.
#[derive(Subcommand)]
enum ProjectCommand {
    /// Register a repository or folder.
    Add {
        /// Defaults to the current directory.
        path: Option<PathBuf>,
        /// Reader-facing name; the stable project key still follows the folder.
        #[arg(long)]
        label: Option<String>,
    },
    /// Clone a repository and register it.
    Clone {
        /// What `git clone` takes, or `owner/name` for one on GitHub.
        url: String,
        /// The directory to make for it; one named after the repository in
        /// the current directory when omitted.
        path: Option<PathBuf>,
        /// Reader-facing name; the stable project key still follows the folder.
        #[arg(long)]
        label: Option<String>,
    },
    /// Make a GitHub repository for a project that has no `origin` and push
    /// its current branch there, with `gh`. Private unless `--public`.
    Publish {
        /// The project's name, as shown by `project list`.
        project: String,
        /// `name`, or `owner/name`; the folder's name when omitted.
        #[arg(long)]
        name: Option<String>,
        /// Let anyone read it.
        #[arg(long)]
        public: bool,
    },
    /// List registered projects.
    List,
    /// Find literal source lines across every active workspace.
    Search {
        /// The project's name, as shown by `project list`.
        project: String,
        /// The text to look for. Taken literally, not as a pattern.
        query: String,
        /// Maximum hits across all workspaces.
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Forget a project. Its files are left alone.
    Remove {
        /// The project's name, as shown by `project list`.
        project: String,
    },
    /// Name a project the way you group it; an empty label clears it.
    Label {
        /// The project's name, as shown by `project list`.
        project: String,
        /// The new label.
        label: String,
    },
    /// The other folders a project's agents may read and change, and have in
    /// each new worktree. A new workspace gets a worktree of every one that
    /// is a repository; any other folder is changed where it is.
    Folders {
        /// The project's name, as shown by `project list`.
        project: String,
        /// A folder to add; repeat for several.
        #[arg(long, value_name = "FOLDER")]
        add: Vec<PathBuf>,
        /// A folder to take out again; its files are left alone.
        #[arg(long, value_name = "FOLDER")]
        remove: Vec<PathBuf>,
    },
    /// What each of a project's repositories wants done in a new worktree, by
    /// its `.ginka/config.json`. Its commands run only once you allow them,
    /// and a changed file is asked about again.
    Setup {
        /// The project's name, as shown by `project list`.
        project: String,
        /// Let the commands run: now in the workspaces that wait for them,
        /// and from here on in every new worktree.
        #[arg(long)]
        allow: bool,
    },
    /// Put a project at a position in the order, 0 first.
    Move {
        /// The project's name, as shown by `project list`.
        project: String,
        /// The zero-based position to move it to.
        index: u32,
    },
}

/// `ginka workspace …`.
#[derive(Subcommand)]
enum StackCommand {
    /// Create a worktree on a new branch cut from another workspace's.
    New {
        /// The workspace to build on, as shown by `workspace list`.
        on: String,
        /// The branch to create. Also becomes the workspace's immutable name.
        branch: String,
    },
    /// Say that a workspace's branch is stacked on another's. Changes no
    /// branch.
    Set {
        /// The workspace on top.
        workspace: String,
        /// The workspace under it.
        on: String,
    },
    /// Take a workspace out of its stack. Changes no branch.
    Unset {
        /// The workspace's id, as shown by `workspace list`.
        workspace: String,
    },
    /// Rebase every branch of a workspace's stack onto the one under it, past
    /// any whose pull request was merged.
    Restack {
        /// Any workspace of the stack.
        workspace: String,
        /// Also push the branches `origin` has, replacing their history there,
        /// and point their pull requests at the branches they are on now.
        #[arg(long)]
        push: bool,
    },
}

#[derive(Debug, Subcommand)]
enum WorkspaceCommand {
    /// List assigned sidebar folders with active and archived member counts.
    Folders {
        /// The project's name, as shown by `project list`.
        project: String,
    },
    /// Leave a workspace without the setup it waits for.
    SkipSetup {
        /// The workspace's id, as shown by `workspace list`.
        workspace: String,
    },
    /// Say what the cleanup rule would do with each archived workspace's
    /// folder, and why one stays. Removes nothing.
    Cleanup {
        /// Limit to one project.
        project: Option<String>,
    },
    /// List workspaces, reconciling against git first.
    List {
        /// Limit to one project.
        project: Option<String>,
    },
    /// Create a worktree on a new branch.
    New {
        /// The project's name, as shown by `project list`.
        project: String,
        /// The branch to create. Also becomes the workspace's immutable name.
        branch: String,
        /// What to branch from. Defaults to the project's default branch.
        #[arg(long)]
        base: Option<String>,
    },
    /// Make somewhere to work with no project at all.
    ///
    /// Creates a dated directory under Ginka's own state and registers it, so
    /// a question that needs a scratch folder does not need a repository.
    Scratch {
        /// What to call it. Defaults to `scratch`.
        name: Option<String>,
    },
    /// Remove a workspace's worktree.
    Remove {
        /// The project's name, as shown by `project list`.
        project: String,
        /// The workspace's immutable name, as shown by `workspace list`.
        name: String,
        /// Remove even when the worktree has uncommitted changes.
        #[arg(long)]
        force: bool,
    },
    /// List the repository's local branches, and where each is checked out.
    Branches {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Check a branch out in a workspace. The workspace keeps its id.
    Checkout {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The branch to check out.
        branch: String,
        /// Create the branch from HEAD first.
        #[arg(long)]
        create: bool,
    },
    /// Merge a workspace's branch into another — by default the branch the
    /// project is on. A conflict is aborted and named.
    Merge {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The branch to merge into.
        #[arg(long)]
        into: Option<String>,
        /// Commit the workspace's uncommitted work with this message first.
        #[arg(long, short)]
        message: Option<String>,
    },
    /// Build zvec-grep's index for a workspace, here in this terminal, so
    /// agents started in it get semantic search. Needs `zg` on PATH.
    Index {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Group a workspace in a sidebar folder without moving its files.
    Folder {
        /// The immutable workspace id, as shown by `workspace list`.
        workspace: String,
        /// Folder name; omit it to return the workspace to the ungrouped list.
        name: Option<String>,
    },
    /// Move several project workspaces into a sidebar folder atomically.
    FolderMany {
        /// All workspace ids must belong to this project.
        project: String,
        /// Between 1 and 256 immutable workspace ids.
        #[arg(required = true, num_args = 1..)]
        workspaces: Vec<String>,
        /// Destination folder; omit to ungroup every target.
        #[arg(long)]
        name: Option<String>,
    },
    /// Put a workspace aside for a while. It leaves the active list, its
    /// agent goes on working, and a question, a failure or a message brings
    /// it back early.
    Snooze {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// For how long: `30m`, `3h`, `2d`. Without it, until it is woken.
        #[arg(long = "for", value_name = "TIME", conflicts_with = "off")]
        for_: Option<String>,
        /// Wake it now.
        #[arg(long)]
        off: bool,
    },
    /// Pin a workspace so it sorts first.
    Pin {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Unpin instead.
        #[arg(long)]
        off: bool,
    },
    /// Pin or unpin several project workspaces atomically.
    PinMany {
        /// All workspace ids must belong to this project.
        project: String,
        /// Between 1 and 256 immutable workspace ids.
        #[arg(required = true, num_args = 1..)]
        workspaces: Vec<String>,
        /// Unpin every target instead.
        #[arg(long)]
        off: bool,
    },
    /// Archive or restore several project workspaces atomically.
    ArchiveMany {
        /// All workspace ids must belong to this project.
        project: String,
        /// Between 1 and 256 immutable workspace ids.
        #[arg(required = true, num_args = 1..)]
        workspaces: Vec<String>,
        /// Restore every target instead.
        #[arg(long)]
        restore: bool,
    },
    /// Archive a workspace without removing its worktree or conversation.
    Archive {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Restore it to the active project tree instead.
        #[arg(long)]
        restore: bool,
    },
    /// Write the line of status the sidebar shows under a workspace, or
    /// clear it by giving none.
    Status {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// One line: what the work is doing, or waiting on.
        note: Option<String>,
    },
}

/// `ginka account …`.
#[derive(Subcommand)]
enum AccountCommand {
    /// List every login, with whether it is signed in and the latest reading
    /// of its rate-limit windows.
    List,
    /// Add a login for a provider.
    ///
    /// Makes a private directory for the provider's CLI to sign into; nothing
    /// is signed in until `account login`. The login shares conversations
    /// with the provider's default one, so any of them can be carried on
    /// from either.
    Add {
        /// A slug, unique across providers: `claude-work`, `codex-personal`.
        id: String,
        /// Which provider's login this is: `claude`, `codex`.
        #[arg(long)]
        provider: String,
        /// What the account is called in the window. The id otherwise.
        #[arg(long)]
        label: Option<String>,
        /// A directory that already holds a login, such as the one an alias
        /// points the CLI at: `~/.claude_personal`.
        #[arg(long)]
        home: Option<PathBuf>,
        /// Keep this login's conversations to itself.
        #[arg(long)]
        isolated: bool,
    },
    /// Let an isolated login share the provider's conversations, moving the
    /// ones it has over to them.
    Share {
        /// The login's id, as shown by `account list`.
        id: String,
    },
    /// Forget a login. Its directory — the vendor's sign-in — is kept unless
    /// asked otherwise.
    Remove {
        /// The login's id, as shown by `account list`.
        id: String,
        /// Delete the directory too, sign-in and all.
        #[arg(long)]
        delete_home: bool,
    },
    /// Select the login future sessions of its provider use.
    Select {
        /// The login's id, as shown by `account list`.
        id: String,
    },
    /// Run the vendor's own sign-in for a login, here in this terminal.
    Login {
        /// The login's id, as shown by `account list`.
        id: String,
    },
    /// Run a login on an OpenAI API key, which its own CLI keeps.
    ///
    /// For Ginka's own agent (`ginka`), Codex and OpenCode. The key is asked for here, or read from a
    /// pipe; it is never an argument, which other programs could see. Ginka
    /// passes it on and keeps no copy.
    ApiKey {
        /// The login's id, as shown by `account list`.
        id: String,
        /// Go ahead although the login is signed in: the key takes the place
        /// of that sign-in.
        #[arg(long)]
        replace: bool,
    },
    /// Ask the provider how much of a login's rate-limit windows is left.
    Refresh {
        /// The login's id, as shown by `account list`.
        id: String,
    },
    /// Spend one of the resets a login has earned, opening its rate-limit
    /// windows early (Codex). It cannot be taken back.
    Reset {
        /// The login's id, as shown by `account list`.
        id: String,
    },
}

/// `ginka slack …`.
#[derive(Subcommand)]
enum SlackCommand {
    /// Whether the connector is configured, connected, and listening where.
    Status,
    /// The channels the bot listens in, and where each one runs.
    Bindings,
    /// Let one more Slack member speak to the bot, by member id (`U…`).
    ///
    /// Written into `settings.json`; the running connector picks it up.
    Allow {
        /// The member id, from the person's Slack profile.
        sender: String,
    },
    /// Post one message into a channel and take it back, to prove the
    /// tokens and the channel id are right.
    Test {
        /// The conversation id (`C…`), not the name.
        channel: String,
    },
}

/// `ginka quick …`.
#[derive(Subcommand)]
enum QuickCommand {
    /// List a project's quick commands and the global ones.
    List {
        /// The project whose own commands to include. Only the global ones
        /// when omitted.
        #[arg(long)]
        project: Option<String>,
    },
    /// Save a shell command (`--shell`) or a prompt (`--prompt`).
    Add {
        /// What lists and menus call it.
        name: String,
        /// The command line, run in a new terminal named after it.
        #[arg(long, conflicts_with = "prompt", required_unless_present = "prompt")]
        shell: Option<String>,
        /// The prompt, sent through the composer.
        #[arg(long)]
        prompt: Option<String>,
        /// The project it belongs to; every project when omitted.
        #[arg(long)]
        project: Option<String>,
    },
    /// Forget a quick command.
    Remove {
        /// The quick command's id, as shown by `quick list`.
        id: String,
    },
    /// Run a shell quick command in a new terminal in the workspace.
    Run {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The quick command's id, as shown by `quick list`.
        id: String,
    },
}

/// `ginka agents …`.
#[derive(Subcommand)]
enum AgentsCommand {
    /// List the agents of the public ACP registry, and which are installed.
    Registry {
        /// Only those with this in their name or description.
        query: Option<String>,
    },
    /// Install an agent from the ACP registry into Ginka's own directory, or
    /// update it. What is run is its maker's; Ginka has not tested it.
    Install {
        /// Its id in the registry.
        id: String,
    },
    /// Take out an agent that was installed from the ACP registry. Its
    /// conversations stay.
    Remove {
        /// Its id in the registry.
        id: String,
    },
    /// Sign in to an agent installed from the ACP registry, in this terminal.
    Login {
        /// Its id in the registry.
        id: String,
        /// Which of its ways to sign in, when it has several.
        #[arg(long)]
        method: Option<String>,
        /// Wait for Return at the end, for a terminal that closes with this.
        #[arg(long, hide = true)]
        hold: bool,
    },
}

/// `ginka approval …`.
#[derive(Subcommand)]
enum ApprovalCommand {
    /// List what agents may always do without asking.
    List {
        /// Only this project's.
        project: Option<String>,
    },
    /// Take one back; the agent asks again next time.
    Forget {
        /// The id `approval list` shows.
        id: i64,
    },
}

/// `ginka settings …`.
#[derive(Subcommand)]
enum SettingsCommand {
    /// Print the daemon's settings as JSON, environment and header values hidden.
    Show,
    /// List the shipped providers and their enabled state and executable override.
    Providers,
    /// Configure a shipped provider for future turns.
    Provider {
        /// The provider, as `settings providers` lists it.
        provider: String,
        /// Make it available again.
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Stop offering it for new turns.
        #[arg(long)]
        disable: bool,
        /// Run this executable instead of the driver's default.
        #[arg(long, conflicts_with = "clear_program")]
        program: Option<String>,
        /// Forget the executable override and use the driver's default.
        #[arg(long)]
        clear_program: bool,
    },
    /// Say what a model costs, in US dollars per million tokens, for the
    /// turns its vendor does not price. `settings show` lists what was said.
    Price {
        /// The model, as `ginka usage` names it.
        model: String,
        /// Fresh input tokens.
        #[arg(long, requires = "output")]
        input: Option<f64>,
        /// Output tokens.
        #[arg(long, requires = "input")]
        output: Option<f64>,
        /// Tokens read from the cache; the input price when left out.
        #[arg(long, requires = "input")]
        cache_read: Option<f64>,
        /// Tokens written to the cache; the input price when left out.
        #[arg(long, requires = "input")]
        cache_write: Option<f64>,
        /// Count and price it as this model instead.
        #[arg(long = "as", value_name = "MODEL", conflicts_with = "input")]
        same_as: Option<String>,
        /// Forget what was said about the model.
        #[arg(long, conflicts_with_all = ["input", "same_as"], required_unless_present_any = ["input", "same_as"])]
        clear: bool,
    },
    /// Add a model Claude, Codex or Gemini takes but does not list, to choose
    /// it like any other. `agents --models` marks the ones added.
    Model {
        /// The agent, as `ginka agents` names it.
        agent: String,
        /// The model, as the agent's own CLI takes it.
        model: String,
        /// Forget one that was added.
        #[arg(long)]
        remove: bool,
    },
    /// Mark a model as a favorite: the window offers those first, whichever
    /// agent runs them. `agents --models` marks them.
    Favorite {
        /// The agent, as `ginka agents` names it.
        agent: String,
        /// The model's id, as `agents --models` prints it.
        model: String,
        /// Take the mark away.
        #[arg(long)]
        remove: bool,
    },
    /// Change one top-level setting. The value is JSON — `false`, `7`,
    /// `["codex"]` — and anything that is not is taken as a string.
    Set {
        /// The setting's name, as `settings show` prints it.
        key: String,
        /// The new value.
        value: String,
    },
}

/// `ginka terminal …`.
#[derive(Subcommand)]
enum TerminalCommand {
    /// The terminals running in a workspace.
    List {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Open a shell in a workspace, and print its id.
    Open {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Type a line into a terminal, and press Enter unless told not to.
    Send {
        /// The terminal id, as printed by `terminal open` or `terminal list`.
        terminal: String,
        /// What to type.
        text: String,
        /// Type the text without pressing Enter after it.
        #[arg(long)]
        no_enter: bool,
    },
    /// Print what a terminal has shown lately, as plain text.
    Read {
        /// The terminal id, as printed by `terminal open` or `terminal list`.
        terminal: String,
    },
    /// Close a terminal and stop its shell.
    Close {
        /// The terminal id, as printed by `terminal open` or `terminal list`.
        terminal: String,
    },
}

/// `ginka cron …`.
#[derive(Subcommand)]
// `Add` carries every field a job has; the arguments are parsed once per run,
// so boxing it would cost every match for memory no one holds.
#[allow(clippy::large_enum_variant)]
enum CronCommand {
    /// List scheduled jobs, with when each fires next and how it last went.
    List {
        /// Only this project's jobs.
        #[arg(long)]
        project: Option<String>,
    },
    /// Schedule a shell command (`--shell`) or a prompt for an agent
    /// (`--prompt` with `--agent`), or a reminder: a prompt sent into an
    /// existing conversation (`--prompt` with `--session`).
    Add {
        /// The project it runs for, by name as `project list` shows it.
        project: String,
        /// What lists call it.
        name: String,
        /// Five cron fields, or `@hourly`, `@daily`, `@weekly`, `@monthly`.
        #[arg(long, conflicts_with = "at", required_unless_present = "at")]
        schedule: Option<String>,
        /// Run once at an RFC 3339 timestamp with a time zone.
        #[arg(
            long,
            conflicts_with = "schedule",
            required_unless_present = "schedule"
        )]
        at: Option<String>,
        /// The command line to run in a terminal.
        #[arg(long, conflicts_with = "prompt", required_unless_present = "prompt")]
        shell: Option<String>,
        /// The prompt to send; needs `--agent` or `--session`.
        #[arg(long)]
        prompt: Option<String>,
        /// The driver that starts a new conversation for the prompt.
        #[arg(long, conflicts_with = "session")]
        agent: Option<String>,
        /// Send the prompt into this conversation, by its id, instead of
        /// starting a new one — a reminder. Its agent answers it.
        #[arg(long, requires = "prompt", conflicts_with = "workspace")]
        session: Option<String>,
        /// A workspace id; the project's own checkout when omitted.
        #[arg(long)]
        workspace: Option<String>,
        /// A shell command run in the checkout before each scheduled firing;
        /// a non-zero exit skips that firing (`gh pr list … | grep -q .`).
        #[arg(long)]
        precheck: Option<String>,
        /// Save it switched off.
        #[arg(long)]
        disabled: bool,
    },
    /// Forget a scheduled job and its history.
    Remove {
        /// The job's id, as shown by `cron list`.
        id: i64,
    },
    /// Fire a job now, as its schedule would.
    Run {
        /// The job's id, as shown by `cron list`.
        id: i64,
    },
    /// A job's firings, most recent first.
    Runs {
        /// The job's id, as shown by `cron list`.
        id: i64,
        /// Maximum firings to print; 50 when omitted, at most 500.
        #[arg(long)]
        limit: Option<u32>,
    },
}

/// `ginka notes …`.
#[derive(Subcommand)]
enum NotesCommand {
    /// List notes, most recently touched first.
    List {
        /// Only this project's notes.
        #[arg(long)]
        project: Option<String>,
        /// Search titles, bodies and tags.
        #[arg(long)]
        query: Option<String>,
        /// Match one tag exactly.
        #[arg(long)]
        tag: Option<String>,
    },
    /// Print one note's markdown.
    Show {
        /// The note's id, as shown by `notes list`.
        id: String,
    },
    /// Write a new note. The body is read from stdin when `--body` is absent.
    Add {
        /// What it is called. Its first line otherwise.
        #[arg(long, default_value = "")]
        title: String,
        /// The markdown body. Read from stdin when omitted.
        #[arg(long)]
        body: Option<String>,
        /// The project it belongs to.
        #[arg(long)]
        project: Option<String>,
        /// Add a tag; repeat for several tags.
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Replace a note's title and body. The body is read from stdin when
    /// `--body` is absent.
    Edit {
        /// The note's id, as shown by `notes list`.
        id: String,
        /// What it is called. Its first line otherwise.
        #[arg(long, default_value = "")]
        title: String,
        /// The markdown body. Read from stdin when omitted.
        #[arg(long)]
        body: Option<String>,
        /// Replace tags; repeat for several tags.
        #[arg(long = "tag", conflicts_with = "clear_tags")]
        tags: Vec<String>,
        /// Remove every tag.
        #[arg(long)]
        clear_tags: bool,
    },
    /// Forget a note.
    Remove {
        /// The note's id, as shown by `notes list`.
        id: String,
    },
}

/// `ginka tickets …`.
#[derive(Subcommand)]
enum TicketsCommand {
    /// List tickets, newest first: open ones unless `--all`.
    List {
        /// Only this workspace's tickets.
        #[arg(long)]
        workspace: Option<String>,
        /// Include started and dismissed tickets.
        #[arg(long)]
        all: bool,
    },
    /// Raise a ticket. The prompt is read from stdin when `--prompt` is
    /// absent.
    Raise {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// A short imperative, the card's heading. The prompt's first line
        /// otherwise.
        #[arg(long, default_value = "")]
        title: String,
        /// One or two sentences for the card: why now, and what it will do.
        #[arg(long, default_value = "")]
        summary: String,
        /// What the new session is told; self-contained.
        #[arg(long)]
        prompt: Option<String>,
        /// Raise it as this session.
        #[arg(long)]
        from: Option<String>,
    },
    /// Start an open ticket in a new session.
    Start {
        /// The ticket's id, as shown by `tickets list`.
        ticket: String,
        /// A driver id; the raising session's agent otherwise.
        #[arg(long)]
        agent: Option<String>,
        /// Cut a new worktree on this branch for it.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Decide against an open ticket.
    Dismiss {
        /// The ticket's id, as shown by `tickets list`.
        ticket: String,
    },
}

/// `ginka browser …`.
#[derive(Subcommand)]
enum BrowserCommand {
    /// Ask the user to start a recording in the browser.
    RequestRecording { workspace: String },
    /// Stop recording and leave the result for user review.
    StopRecording { workspace: String },
    /// Capture the visible page and remember it for comparison.
    Screenshot {
        /// The workspace id.
        workspace: String,
    },
    /// Return the last screenshot and a new one, in that order.
    Compare {
        /// The workspace id.
        workspace: String,
    },
    /// Recent console messages and exceptions for this page.
    Console {
        /// The workspace id.
        workspace: String,
    },
    /// Recent request outcomes without headers or bodies.
    Network {
        /// The workspace id.
        workspace: String,
    },
    /// Click a point in the viewport.
    ClickAt {
        /// The workspace id.
        workspace: String,
        /// Starting horizontal coordinate in CSS pixels.
        x: u32,
        /// Starting vertical coordinate in CSS pixels.
        y: u32,
    },
    /// Move the pointer to a point in the viewport.
    Hover {
        /// The workspace id.
        workspace: String,
        /// Starting horizontal coordinate in CSS pixels.
        x: u32,
        /// Starting vertical coordinate in CSS pixels.
        y: u32,
    },
    /// Drag between two points in the viewport.
    Drag {
        /// The workspace id.
        workspace: String,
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
    Tabs {
        /// The workspace id.
        workspace: String,
    },
    /// Open a web address in a new tab.
    NewTab {
        /// The workspace id.
        workspace: String,
        /// An HTTP or HTTPS address.
        url: String,
    },
    /// Select a tab by its stable number.
    SwitchTab {
        /// The workspace id.
        workspace: String,
        /// Tab number from the tab list.
        tab: u32,
    },
    /// Close the active tab, keeping at least one.
    CloseTab {
        /// The workspace id.
        workspace: String,
    },
    /// Stop agent control and return the browser to the user.
    Handoff {
        /// The workspace id.
        workspace: String,
    },
    /// Open a web page.
    Open {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The address, such as `localhost:3000`.
        url: String,
    },
    /// Read the page that is open.
    Read {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Click something on the page.
    Click {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// A number from the last output, or a CSS selector.
        target: String,
    },
    /// Put text in a field, or choose an option by its label.
    Type {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// A number from the last output, or a CSS selector.
        target: String,
        /// What the field is to hold, in place of what it holds.
        text: String,
        /// Press Enter afterwards.
        #[arg(long)]
        submit: bool,
    },
    /// Press a key, such as `Enter`, `Escape` or `ArrowDown`.
    Press {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The key, as `KeyboardEvent.key` names it.
        key: String,
        /// What has it; whatever is focused when omitted.
        target: Option<String>,
    },
    /// Scroll most of a screen, or to something.
    Scroll {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// A number from the last output, or a CSS selector.
        target: Option<String>,
        /// Up rather than down.
        #[arg(long, conflicts_with = "target")]
        up: bool,
    },
    /// Wait until the page shows some text.
    Wait {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The text.
        text: String,
    },
    /// Run a JavaScript expression in the page and print what it gives.
    Evaluate {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The expression, awaited if it is a promise.
        script: String,
    },
    /// Go back one page.
    Back {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Go forward one page.
    Forward {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Load the page again.
    Reload {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Show the page at a size, or at the panel's own when none is given.
    Resize {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// Width in CSS pixels.
        #[arg(requires = "height")]
        width: Option<u32>,
        /// Height in CSS pixels.
        height: Option<u32>,
    },
}

impl BrowserCommand {
    fn request(self) -> Request {
        use ginka_protocol::model::BrowserAction;
        let (workspace, action) = match self {
            Self::RequestRecording { workspace } => (workspace, BrowserAction::RequestRecording),
            Self::StopRecording { workspace } => (workspace, BrowserAction::StopRecording),
            Self::Screenshot { workspace } => (workspace, BrowserAction::Screenshot),
            Self::Compare { workspace } => (workspace, BrowserAction::Compare),
            Self::Console { workspace } => (workspace, BrowserAction::Console),
            Self::Network { workspace } => (workspace, BrowserAction::Network),
            Self::ClickAt { workspace, x, y } => (workspace, BrowserAction::ClickAt { x, y }),
            Self::Hover { workspace, x, y } => (workspace, BrowserAction::Hover { x, y }),
            Self::Drag {
                workspace,
                x,
                y,
                to_x,
                to_y,
            } => (workspace, BrowserAction::Drag { x, y, to_x, to_y }),
            Self::Tabs { workspace } => (workspace, BrowserAction::Tabs),
            Self::NewTab { workspace, url } => (workspace, BrowserAction::NewTab { url }),
            Self::SwitchTab { workspace, tab } => (workspace, BrowserAction::SwitchTab { tab }),
            Self::CloseTab { workspace } => (workspace, BrowserAction::CloseTab),
            Self::Handoff { workspace } => (workspace, BrowserAction::Handoff),
            Self::Open { workspace, url } => (workspace, BrowserAction::Open { url }),
            Self::Read { workspace } => (workspace, BrowserAction::Read),
            Self::Click { workspace, target } => (workspace, BrowserAction::Click { target }),
            Self::Type {
                workspace,
                target,
                text,
                submit,
            } => (
                workspace,
                BrowserAction::Type {
                    target,
                    text,
                    submit,
                },
            ),
            Self::Press {
                workspace,
                key,
                target,
            } => (workspace, BrowserAction::Press { key, target }),
            Self::Scroll {
                workspace,
                target,
                up,
            } => (workspace, BrowserAction::Scroll { target, up }),
            Self::Wait { workspace, text } => (workspace, BrowserAction::Wait { text }),
            Self::Evaluate { workspace, script } => (workspace, BrowserAction::Evaluate { script }),
            Self::Back { workspace } => (workspace, BrowserAction::Back),
            Self::Forward { workspace } => (workspace, BrowserAction::Forward),
            Self::Reload { workspace } => (workspace, BrowserAction::Reload),
            Self::Resize {
                workspace,
                width,
                height,
            } => (
                workspace,
                BrowserAction::Resize {
                    size: width.zip(height),
                },
            ),
        };
        Request::UseBrowser {
            workspace: WorkspaceId(workspace),
            action,
        }
    }
}

/// `ginka skills …`.
#[derive(Subcommand)]
enum SkillsCommand {
    /// List every skill, grouped across the places it was installed.
    List {
        /// Only this project's skills, plus the user's own.
        #[arg(long)]
        project: Option<String>,
        /// Only what an agent in this workspace finds.
        #[arg(long, conflicts_with = "project")]
        workspace: Option<String>,
    },
    /// Create a shared skill under the user or a registered project.
    Create {
        /// A lowercase slug; the skill's directory is named after it.
        name: String,
        /// Short description shown in skill pickers.
        #[arg(long)]
        description: String,
        /// Markdown instructions for the agent.
        #[arg(long)]
        body: String,
        /// Create under this registered project instead of the user home.
        #[arg(long)]
        project: Option<String>,
    },
    /// Turn every copy of a skill on.
    Enable {
        /// The skill's name, as shown by `skills list`.
        name: String,
        /// Look only in this project's directories, not every registered
        /// project's.
        #[arg(long)]
        project: Option<String>,
    },
    /// Hide a skill from every agent by renaming its SKILL.md. Nothing is
    /// deleted.
    Disable {
        /// The skill's name, as shown by `skills list`.
        name: String,
        /// Look only in this project's directories, not every registered
        /// project's.
        #[arg(long)]
        project: Option<String>,
    },
    /// Install the skills that teach an agent to drive Ginka into Claude
    /// Code's and Codex's skills directories.
    Install {
        /// Replace a different file of the same name.
        #[arg(long)]
        force: bool,
    },
}

/// `ginka session …`.
#[derive(Subcommand)]
enum SessionCommand {
    /// Wait until an agent stops working, and print what it ended on.
    ///
    /// An agent that is asking something has stopped too. Exits with an error
    /// when the time runs out first.
    Wait {
        /// The session's id, as shown by `session list`.
        session: String,
        /// The most seconds to wait.
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Print what you might say next, as the session's agent sees it.
    ///
    /// Asks a cheap model once, on the session's login. Prints nothing when
    /// nothing clearly follows, and sends nothing.
    Suggest {
        /// The session's id, as shown by `session list`.
        session: String,
    },
    /// List sessions, most recently active first.
    List {
        /// Limit to one workspace, by id.
        workspace: Option<String>,
    },
    /// Start an agent in a workspace.
    Start {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The opening prompt.
        prompt: String,
        /// Which agent to run.
        #[arg(long, default_value = "claude")]
        agent: String,
        /// The provider's model id. The provider's default otherwise.
        #[arg(long)]
        model: Option<String>,
        /// Reasoning level advertised for the selected model.
        #[arg(long)]
        reasoning_effort: Option<String>,
        /// Service tier advertised for the selected model.
        #[arg(long)]
        service_tier: Option<String>,
        /// Which login to run on, by id. The provider's active account otherwise.
        #[arg(long)]
        account: Option<String>,
        /// What the agent may touch: read-only, ask (edit freely, and be
        /// asked about anything outside the worktree), auto (never ask) or
        /// full (never ask, and no sandbox). Defaults to ask.
        #[arg(long, value_parser = parse_access)]
        access: Option<ginka_protocol::AccessMode>,
    },
    /// Send a follow-up. Queued if the agent is still working.
    Send {
        /// The session id, as shown by `session list`.
        session: String,
        /// The message.
        text: String,
        /// Send it as this session, which the receiver is told, with how to
        /// answer.
        #[arg(long)]
        from: Option<String>,
    },
    /// List follow-ups waiting behind the active turn.
    Queue {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// Replace one queued follow-up without moving it.
    QueueEdit {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's id, as shown by `session queue`.
        id: u64,
        /// The replacement text.
        text: String,
    },
    /// Remove one queued follow-up.
    QueueRemove {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's id, as shown by `session queue`.
        id: u64,
    },
    /// Move one queued follow-up to a zero-based position.
    QueueMove {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's id, as shown by `session queue`.
        id: u64,
        /// The zero-based position to move it to.
        index: u32,
    },
    /// Inject one queued follow-up into the active turn when supported.
    QueueSendNow {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's id, as shown by `session queue`.
        id: u64,
    },
    /// Edit a sent prompt, by the position `session log` shows it at, and
    /// run the conversation again from it in a new session.
    Edit {
        /// The session id, as shown by `session list`.
        session: String,
        /// The prompt's transcript position, as `session log` shows it.
        seq: u64,
        /// The edited prompt.
        text: String,
    },
    /// Queue a follow-up even where the running turn could take it now.
    QueueAdd {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's text.
        text: String,
    },
    /// Stop the running turn and send this queued follow-up next.
    QueueInterrupt {
        /// The session id, as shown by `session list`.
        session: String,
        /// The follow-up's id, as shown by `session queue`.
        id: u64,
    },
    /// Hold the queue, or let it go with `--resume`.
    QueuePause {
        /// The session id, as shown by `session list`.
        session: String,
        /// Let the held queue go instead of holding it.
        #[arg(long)]
        resume: bool,
    },
    /// Throw away every queued follow-up.
    QueueClear {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// Compact an idle provider conversation's context.
    Compact {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// Answer a question, plan or permission request in a running turn.
    Respond {
        /// The session id, as shown by `session list`.
        session: String,
        /// The request id shown in the transcript.
        request_id: String,
        /// The answer: an option's text, free text, or the approval decision.
        /// Words answer every question a card asks.
        #[arg(required_unless_present_any = ["answer", "skip"])]
        response: Option<String>,
        /// Answer one of a card's questions: `"Which database?=SQLite"`.
        /// Repeat it for several questions, or for several picks in one.
        #[arg(long, conflicts_with_all = ["response", "skip"])]
        answer: Vec<String>,
        /// Skip the card's questions without answering them.
        #[arg(long, conflicts_with = "response")]
        skip: bool,
    },
    /// Replace provider options for later turns. Omitted options use the
    /// provider default.
    Options {
        /// The session id, as shown by `session list`.
        session: String,
        /// The provider's model id.
        #[arg(long)]
        model: Option<String>,
        /// Reasoning level advertised for the model.
        #[arg(long)]
        reasoning_effort: Option<String>,
        /// Service tier advertised for the model.
        #[arg(long)]
        service_tier: Option<String>,
    },
    /// Change what a conversation's agent may do without asking, from its next
    /// turn on.
    Access {
        /// The session id, as shown by `session list`.
        session: String,
        /// `read-only`, `ask`, `auto` or `full`.
        #[arg(value_parser = parse_access)]
        mode: ginka_protocol::AccessMode,
    },
    /// Stop an agent's process tree.
    Cancel {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// Rename a conversation.
    Rename {
        /// The session id, as shown by `session list`.
        session: String,
        /// The new title.
        title: String,
    },
    /// Forget a session, its transcript and its checkpoints.
    Remove {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// Take a copy of a conversation as it was, and carry on from there.
    ///
    /// With `--agent` or `--account` the conversation moves: the new agent
    /// cannot continue the old one's thread, so it is handed a digest of the
    /// transcript with its first prompt.
    Fork {
        /// The session id, as shown by `session list`.
        session: String,
        /// The transcript position to fork at. Defaults to all of it.
        #[arg(long)]
        after: Option<u64>,
        /// Carry the conversation over to another agent: claude, codex.
        #[arg(long)]
        agent: Option<String>,
        /// The model for the fork. Defaults to the agent's own.
        #[arg(long)]
        model: Option<String>,
        /// The login the fork runs on, by id.
        #[arg(long)]
        account: Option<String>,
    },
    /// Carry a conversation on, in place, on another login or agent.
    ///
    /// Between logins that share conversations the agent keeps its own
    /// thread. Otherwise it is handed a digest of the transcript with its
    /// next prompt.
    Switch {
        /// The session id, as shown by `session list`.
        session: String,
        /// The login to go on with, by id.
        #[arg(long)]
        account: Option<String>,
        /// The agent to go on with: claude, codex.
        #[arg(long)]
        agent: Option<String>,
        /// The model for later turns.
        #[arg(long)]
        model: Option<String>,
    },
    /// Carry a conversation on, in place, in another workspace.
    ///
    /// The workspace may be of another project. What the agent changed stays
    /// where it is; with its next prompt the agent is handed a digest of the
    /// transcript.
    Move {
        /// The session id, as shown by `session list`.
        session: String,
        /// The workspace to go on in, as `project/name`.
        workspace: String,
    },
    /// Carry a session on in the agent's own CLI.
    ///
    /// Prints the command; `--run` runs it here. What is said there comes
    /// back to Ginka with the session's next message, or with `session sync`.
    Resume {
        /// The session id, as shown by `session list`.
        session: String,
        /// Run the command in this terminal instead of printing it.
        #[arg(long)]
        run: bool,
    },
    /// Read what the agent's own CLI has added to a session's thread.
    Sync {
        /// The session id, as shown by `session list`.
        session: String,
    },
    /// List conversations an agent's own CLI started in a workspace's
    /// directory, which Ginka can adopt.
    Cli {
        /// The workspace, by id.
        workspace: String,
    },
    /// Bring a conversation started in an agent's CLI into Ginka and carry
    /// on from it: the next turn resumes the same thread.
    Adopt {
        /// The workspace it was started in, by id.
        workspace: String,
        /// The agent whose CLI started it: claude, codex.
        agent: String,
        /// The vendor's id for it, as `ginka session cli` lists it.
        id: String,
    },
    /// Find what was said, across conversations.
    Search {
        /// The text to look for.
        query: String,
        /// Limit to one workspace, by id.
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Print a session's transcript.
    Log {
        /// The session id, as shown by `session list`.
        session: String,
        /// Start after this transcript position.
        #[arg(long)]
        after: Option<u64>,
    },
}

/// Changing the MCP servers every agent is handed, or those an agent CLI is
/// configured with, through that CLI.
#[derive(Subcommand)]
enum McpServersAction {
    /// Add a server: `--url <URL>`, or the command after `--`.
    Add {
        /// all, for every agent Ginka starts, or claude or codex, for that
        /// CLI's own configuration.
        provider: String,
        /// What the server is called.
        name: String,
        /// user (every project), project (the workspace's `.mcp.json`) or
        /// local (this project, for you only). Codex and all have user only.
        #[arg(long, default_value = "user")]
        scope: String,
        /// The address of a server reached over HTTP.
        #[arg(long, conflicts_with = "command")]
        url: Option<String>,
        /// Ask for a key for the server, or read it from standard input. It is
        /// sent as a bearer token. Only with `all`.
        #[arg(long, requires = "url")]
        key: bool,
        /// Send the key as it is, in this header.
        #[arg(long, value_name = "HEADER", requires = "key")]
        key_header: Option<String>,
        /// The program and its arguments, after `--`.
        #[arg(last = true, required_unless_present = "url")]
        command: Vec<String>,
    },
    /// Remove a server.
    Remove {
        /// all, claude or codex.
        provider: String,
        /// The server's configured name.
        name: String,
        /// user, project or local. The agent CLI picks when omitted.
        #[arg(long)]
        scope: Option<String>,
    },
}

/// `ginka review …`.
#[derive(Subcommand)]
enum ReviewCommand {
    /// Leave a comment on a file, and a line of it.
    Add {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The file, relative to the worktree root.
        path: String,
        /// What is wrong with it.
        text: String,
        /// The line it is about. Omitted, the comment is about the file.
        #[arg(long)]
        line: Option<u32>,
        /// The last line of a range that starts at `--line`.
        #[arg(long, requires = "line")]
        end_line: Option<u32>,
    },
    /// Every comment waiting, in reading order.
    List {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Take one comment back.
    Remove {
        /// The comment's id, as shown by `review list`.
        comment: String,
    },
    /// Send the batch to a session's agent as one message.
    Send {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
        /// The session id, as shown by `session list`.
        session: String,
    },
}

/// `ginka checkpoint …`.
#[derive(Subcommand)]
enum CheckpointCommand {
    /// List a workspace's checkpoints, newest first.
    List {
        /// The workspace id, as shown by `workspace list`.
        workspace: String,
    },
    /// Undo a completed turn, preserving its initial files and staging.
    /// Refuses later edits, changed HEAD and active overlapping agents.
    Undo {
        /// The completed turn's checkpoint id, from `checkpoint list`.
        checkpoint: String,
    },
    /// Put a workspace back to a checkpoint's state.
    ///
    /// What is there now is snapshotted first, so this is reversible.
    Restore {
        /// The checkpoint's id, as shown by `checkpoint list`.
        checkpoint: String,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::from_env()?;
    paths.ensure()?;
    let app: settings::AppSettings = settings::load(&paths.app_settings());
    ginka_core::i18n::init(app.locale.as_deref());

    let host = cli
        .host
        .as_deref()
        .map(|name| hosts::find(&paths, name))
        .transpose()?;
    if let Some(host) = &host {
        if matches!(
            cli.command,
            Command::Host(_) | Command::Mcp | Command::Daemon(DaemonCommand::Stdio)
        ) {
            anyhow::bail!("--host does not go with this command");
        }
        // What runs here in this terminal has to run there in that one.
        if matches!(
            cli.command,
            Command::Doctor
                | Command::Account(AccountCommand::Login { .. })
                | Command::Agents {
                    command: Some(AgentsCommand::Login { .. }),
                    ..
                }
                | Command::Workspace(WorkspaceCommand::Index { .. })
                | Command::Session(SessionCommand::Resume { run: true, .. })
        ) {
            return hosts::run_there(host);
        }
        if let Command::Project(ProjectCommand::Add { path, .. }) = &cli.command {
            hosts::check_path(path.as_deref())?;
        }
        if let Command::Project(ProjectCommand::Clone {
            path: Some(path), ..
        }) = &cli.command
        {
            hosts::check_path(Some(path))?;
        }
        if let Command::Project(ProjectCommand::Folders { add, remove, .. }) = &cli.command {
            for path in add.iter().chain(remove) {
                hosts::check_path(Some(path))?;
            }
        }
    }
    // Left out, the folder is that machine's to choose, and the address is
    // not read as a path of this one.
    let clone_there = match &cli.command {
        Command::Project(ProjectCommand::Clone { url, path, label }) if host.is_some() => {
            Some(Request::CloneProject {
                url: url.clone(),
                into: path.clone(),
                label: label.clone(),
            })
        }
        _ => None,
    };
    let at = Discovery::new(paths.daemon_handshake())
        .with_home(paths.root())
        .on_host(host);

    match cli.command {
        Command::Doctor => doctor(&paths),
        Command::Mcp => mcp::serve(&paths, &at),
        Command::Daemon(command) => daemon(&paths, &at, command, cli.json),
        Command::Host(command) => hosts::run(&paths, command, cli.json),
        Command::Session(SessionCommand::Wait { session, timeout }) => {
            session_wait(&at, &session, timeout, cli.json)
        }
        Command::Session(SessionCommand::Suggest { session }) => {
            session_suggest(&at, &session, cli.json)
        }
        Command::Account(AccountCommand::Login { id }) => account_login(&at, &id),
        Command::Account(AccountCommand::ApiKey { id, replace }) => {
            account_api_key(&at, id, replace)
        }
        Command::Session(SessionCommand::Resume { session, run: true }) => {
            resume_here(&at, &session)
        }
        Command::Import {
            path: None,
            all: true,
            days,
        } => import_all(&at, days, cli.json),
        Command::Import {
            path: Some(path),
            days,
            ..
        } => import(&at, &path, days, cli.json),
        Command::Tui { session } => ginka_tui::run(at, cli.host.as_deref(), session),
        Command::Commit {
            workspace,
            generate: true,
            staged,
            agent,
            paths: selected_paths,
            ..
        } => commit_generated(&at, &workspace, staged, agent, selected_paths, cli.json),
        Command::Commit {
            workspace,
            message: Some(message),
            staged,
            amend,
            fix_with_agent: true,
            ..
        } => commit_or_hand_over(&at, &workspace, message, staged, amend, cli.json),
        Command::Agents {
            check_updates: true,
            ..
        } => agent_updates(&at, cli.json),
        Command::Agents {
            command: Some(AgentsCommand::Registry { query }),
            ..
        } => registry_agents(&at, query.as_deref(), cli.json),
        Command::Agents {
            command: Some(AgentsCommand::Login { id, method, hold }),
            ..
        } => {
            let ended = registry_agent_login(&paths, &id, method.as_deref());
            if !hold {
                return ended;
            }
            if let Err(error) = ended {
                eprintln!("{error:#}");
            }
            println!("{}", rust_i18n::t!("cli.registry.login.close"));
            std::io::stdin().read_line(&mut String::new())?;
            Ok(())
        }
        Command::Agents { models: true, .. } if !cli.json => agent_models(&at),
        Command::Pr {
            workspace,
            draft,
            generate: true,
            agent,
        } => pull_request_generated(&at, &workspace, draft, agent, cli.json),
        Command::Workspace(WorkspaceCommand::Index { workspace }) => {
            workspace_index(&at, &workspace)
        }
        command => {
            // Read before the command is consumed: how a diff is printed is
            // the one thing the response alone does not say.
            let patch = matches!(command, Command::Changes { patch: true, .. });
            let showing_note = match &command {
                Command::Notes(NotesCommand::Show { id }) => Some(id.clone()),
                _ => None,
            };
            let amending = matches!(command, Command::Commit { amend: true, .. });
            let image_out = match &command {
                Command::ImageDiff { out_dir, .. } => Some(
                    out_dir
                        .clone()
                        .unwrap_or_else(|| std::path::PathBuf::from(".")),
                ),
                _ => None,
            };
            let allowing = matches!(
                command,
                Command::Project(ProjectCommand::Setup { allow: true, .. })
            );
            let mut request = match clone_there {
                Some(request) => request,
                None => request_for(command)?,
            };
            let response = smol::block_on(async {
                let client = connect(&at).await?;
                if let (true, Request::ProjectSetup { project }) = (allowing, &request) {
                    request = allow_setups(&client, project.clone()).await?;
                }
                client
                    .request(request)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))
            })?;
            // An amend answers like a commit; say which one happened.
            if let (true, Response::Committed { commit }) = (amending, &response)
                && !cli.json
            {
                println!(
                    "{}",
                    rust_i18n::t!("cli.amended", commit = &commit[..commit.len().min(12)])
                );
                return Ok(());
            }
            if let (Some(dir), Response::ImageDiff { before, after }) = (&image_out, &response)
                && !cli.json
            {
                write_image_sides(dir, before.as_ref(), after.as_ref())?;
                return Ok(());
            }
            let response = match (showing_note, response) {
                (Some(id), Response::Notes { notes }) => {
                    let note = notes
                        .into_iter()
                        .find(|note| note.id == id)
                        .ok_or_else(|| anyhow::anyhow!("no note with id {id}"))?;
                    if !cli.json {
                        println!("{}", note.body);
                        return Ok(());
                    }
                    Response::Note { note }
                }
                (_, response) => response,
            };
            // A script has to be able to tell a stack left half done.
            let unfinished = matches!(
                &response,
                Response::Restacked { outcome }
                    if outcome.stopped.is_some() || outcome.problem.is_some()
            );
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print(response, patch);
            }
            if unfinished {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

/// Write a changed image's sides as `before.<ext>` and `after.<ext>` in
/// `dir`, printing each path, or saying a side has no image.
fn write_image_sides(
    dir: &std::path::Path,
    before: Option<&ginka_protocol::model::FileImage>,
    after: Option<&ginka_protocol::model::FileImage>,
) -> Result<()> {
    use base64::Engine as _;
    std::fs::create_dir_all(dir)?;
    for (name, side) in [("before", before), ("after", after)] {
        match side {
            Some(image) => {
                let extension = image.media_type.rsplit('/').next().unwrap_or("img");
                let path = dir.join(format!("{name}.{extension}"));
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&image.data_base64)
                    .context("the daemon sent an image that is not base64")?;
                std::fs::write(&path, bytes)?;
                println!("{name}\t{}", path.display());
            }
            None => println!("{name}\t{}", rust_i18n::t!("cli.image_diff.none")),
        }
    }
    Ok(())
}

/// Find the daemon, starting one if there is none.
async fn connect(daemon: &Discovery) -> Result<Client> {
    daemon
        .connect(None)
        .await
        .context("could not reach the daemon")
}

/// Turn a subcommand into the one request that carries it out.
/// A note's body: the flag's, or everything on stdin, so `ginka notes add <
/// steps.md` keeps a file as a note.
fn body_or_stdin(body: Option<String>) -> Result<String> {
    use std::io::Read as _;
    match body {
        Some(body) => Ok(body),
        None => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            Ok(text)
        }
    }
}

fn request_for(command: Command) -> Result<Request> {
    Ok(match command {
        Command::Project(ProjectCommand::Add { path, label }) => Request::AddProject {
            // From here: the daemon would read `.` from where it was started.
            path: std::env::current_dir()?.join(path.unwrap_or_default()),
            label,
        },
        Command::Project(ProjectCommand::Clone { url, path, label }) => {
            let here = std::env::current_dir()?;
            let into = match path {
                Some(path) => here.join(path),
                None => here.join(ginka_core::clone::folder_for(&url)?),
            };
            // A path names a repository here, not where the daemon runs.
            let url = match std::path::Path::new(&url).canonicalize() {
                Ok(path) => path.display().to_string(),
                Err(_) => url,
            };
            Request::CloneProject {
                url,
                into: Some(into),
                label,
            }
        }
        Command::Project(ProjectCommand::Publish {
            project,
            name,
            public,
        }) => Request::PublishProject {
            project: ProjectName(project),
            repository: name,
            public,
        },
        Command::Project(ProjectCommand::List) => Request::ListProjects,
        Command::Project(ProjectCommand::Search {
            project,
            query,
            limit,
        }) => Request::SearchProject {
            project: ProjectName(project),
            query,
            limit,
        },
        Command::Project(ProjectCommand::Remove { project }) => Request::RemoveProject {
            project: ProjectName(project),
        },
        Command::Project(ProjectCommand::Label { project, label }) => Request::SetProjectLabel {
            project: ProjectName(project),
            label,
        },
        Command::Project(ProjectCommand::Folders {
            project,
            add,
            remove,
        }) => {
            let here = std::env::current_dir()?;
            let from_here =
                |paths: Vec<PathBuf>| paths.into_iter().map(|path| here.join(path)).collect();
            Request::EditProjectFolders {
                project: ProjectName(project),
                add: from_here(add),
                remove: from_here(remove),
            }
        }
        Command::Project(ProjectCommand::Setup { project, .. }) => Request::ProjectSetup {
            project: ProjectName(project),
        },
        Command::Workspace(WorkspaceCommand::SkipSetup { workspace }) => Request::SkipSetup {
            workspace: WorkspaceId(workspace),
        },
        Command::Project(ProjectCommand::Move { project, index }) => Request::MoveProject {
            project: ProjectName(project),
            index,
        },

        Command::Workspace(WorkspaceCommand::Folders { project }) => {
            Request::ListWorkspaceFolders {
                project: ProjectName(project),
            }
        }
        Command::Workspace(WorkspaceCommand::Cleanup { project }) => Request::PreviewCleanup {
            project: project.map(ProjectName),
        },
        Command::Workspace(WorkspaceCommand::List { project }) => Request::ListWorkspaces {
            project: project.map(ProjectName),
        },
        Command::Workspace(WorkspaceCommand::New {
            project,
            branch,
            base,
        }) => Request::CreateWorkspace {
            project: ProjectName(project),
            branch,
            base,
        },
        Command::Workspace(WorkspaceCommand::Scratch { name }) => {
            Request::CreateScratchWorkspace { name }
        }
        Command::Workspace(WorkspaceCommand::Remove {
            project,
            name,
            force,
        }) => Request::RemoveWorkspace {
            workspace: WorkspaceId::new(&ProjectName(project), &name),
            force,
        },
        Command::Workspace(WorkspaceCommand::Folder { workspace, name }) => {
            Request::SetWorkspaceFolder {
                workspace: WorkspaceId(workspace),
                folder: name,
            }
        }
        Command::Workspace(WorkspaceCommand::FolderMany {
            project,
            workspaces,
            name,
        }) => Request::SetWorkspaceFolders {
            project: ProjectName(project),
            workspaces: workspaces.into_iter().map(WorkspaceId).collect(),
            folder: name,
        },
        Command::Workspace(WorkspaceCommand::Snooze {
            workspace,
            for_,
            off,
        }) => Request::SnoozeWorkspace {
            workspace: WorkspaceId(workspace),
            until: match for_ {
                _ if off => None,
                None => Some(ginka_protocol::model::SNOOZED_INDEFINITELY),
                Some(time) => Some(now() + seconds_in(&time)?),
            },
        },
        Command::Workspace(WorkspaceCommand::Pin { workspace, off }) => Request::PinWorkspace {
            workspace: WorkspaceId(workspace),
            pinned: !off,
        },
        Command::Workspace(WorkspaceCommand::PinMany {
            project,
            workspaces,
            off,
        }) => Request::PinWorkspaces {
            project: ProjectName(project),
            workspaces: workspaces.into_iter().map(WorkspaceId).collect(),
            pinned: !off,
        },
        Command::Workspace(WorkspaceCommand::ArchiveMany {
            project,
            workspaces,
            restore,
        }) => Request::ArchiveWorkspaces {
            project: ProjectName(project),
            workspaces: workspaces.into_iter().map(WorkspaceId).collect(),
            archived: !restore,
        },
        Command::Workspace(WorkspaceCommand::Archive { workspace, restore }) => {
            Request::ArchiveWorkspace {
                workspace: WorkspaceId(workspace),
                archived: !restore,
            }
        }
        Command::Workspace(WorkspaceCommand::Status { workspace, note }) => {
            Request::SetWorkspaceStatus {
                workspace: Some(WorkspaceId(workspace)),
                path: None,
                note,
            }
        }

        Command::Machine => Request::Machine,
        Command::Agents {
            command: Some(AgentsCommand::Install { id }),
            ..
        } => Request::InstallRegistryAgent { id },
        Command::Agents {
            command: Some(AgentsCommand::Remove { id }),
            ..
        } => Request::RemoveRegistryAgent { id },
        Command::Agents { .. } => Request::ListAgents,
        Command::Slack(SlackCommand::Status) | Command::Slack(SlackCommand::Bindings) => {
            Request::ListConnectors
        }
        Command::Slack(SlackCommand::Allow { sender }) => Request::AllowConnectorSender {
            connector: "slack".to_string(),
            sender,
        },
        Command::Slack(SlackCommand::Test { channel }) => Request::TestConnector {
            connector: "slack".to_string(),
            channel,
        },
        Command::Account(AccountCommand::List) => Request::Accounts,
        Command::Account(AccountCommand::Add {
            id,
            provider,
            label,
            home,
            isolated,
        }) => Request::AddAccount {
            provider: ProviderKind::parse(&provider).ok_or_else(|| {
                anyhow::anyhow!(
                    "no provider named {provider}; one of: {}",
                    ProviderKind::ALL
                        .iter()
                        .map(|kind| kind.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
            label: label.unwrap_or_else(|| id.clone()),
            id: AccountId(id),
            // The daemon has no idea what this shell's directory is.
            home: home
                .map(|home| {
                    std::path::absolute(&home)
                        .with_context(|| format!("reading {}", home.display()))
                })
                .transpose()?,
            isolated,
        },
        Command::Account(AccountCommand::Share { id }) => {
            Request::ShareAccount { id: AccountId(id) }
        }
        Command::Import { .. } => Request::CliDirectories,
        Command::Session(SessionCommand::Switch {
            session,
            account,
            agent,
            model,
        }) => Request::SwitchSession {
            session: SessionId(session),
            account: account.map(AccountId),
            agent,
            model,
        },
        Command::Session(SessionCommand::Move { session, workspace }) => Request::MoveSession {
            session: SessionId(session),
            workspace: WorkspaceId(workspace),
        },
        Command::Session(SessionCommand::Resume { session, .. }) => Request::ResumeCommand {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::Sync { session }) => Request::SyncCliSession {
            session: SessionId(session),
        },
        Command::Account(AccountCommand::Remove { id, delete_home }) => Request::RemoveAccount {
            id: AccountId(id),
            delete_home,
        },
        Command::Account(AccountCommand::Select { id }) => {
            Request::SelectAccount { id: AccountId(id) }
        }
        Command::Account(AccountCommand::Refresh { id }) => Request::RefreshPlanUsage {
            account: AccountId(id),
        },
        Command::Account(AccountCommand::Reset { id }) => Request::SpendResetCredit {
            account: AccountId(id),
        },
        Command::Account(AccountCommand::Login { .. }) => {
            unreachable!("a login is run here, not asked of the daemon")
        }
        Command::Account(AccountCommand::ApiKey { .. }) => {
            unreachable!("the key is asked for first")
        }
        Command::Usage { days, models } => Request::Usage {
            days: Some(days),
            models,
        },
        Command::Workspace(WorkspaceCommand::Branches { workspace }) => Request::ListBranches {
            workspace: WorkspaceId(workspace),
        },
        Command::Workspace(WorkspaceCommand::Checkout {
            workspace,
            branch,
            create,
        }) => Request::CheckoutBranch {
            workspace: WorkspaceId(workspace),
            branch,
            create,
        },
        Command::Workspace(WorkspaceCommand::Merge {
            workspace,
            into,
            message,
        }) => Request::MergeWorkspace {
            workspace: WorkspaceId(workspace),
            into,
            message,
        },
        Command::Browser(command) => command.request(),
        Command::Skills(SkillsCommand::Install { force }) => {
            Request::InstallBundledSkills { force }
        }
        Command::Skills(SkillsCommand::List { project, workspace }) => Request::ListSkills {
            project: project.map(ProjectName),
            workspace: workspace.map(WorkspaceId),
            query: None,
        },
        Command::Skills(SkillsCommand::Create {
            name,
            description,
            body,
            project,
        }) => Request::CreateSkill {
            name,
            description,
            body,
            project: project.map(ProjectName),
        },
        Command::Skills(SkillsCommand::Enable { name, project }) => Request::SetSkillEnabled {
            name,
            enabled: true,
            project: project.map(ProjectName),
        },
        Command::Skills(SkillsCommand::Disable { name, project }) => Request::SetSkillEnabled {
            name,
            enabled: false,
            project: project.map(ProjectName),
        },
        Command::Commands { workspace } => Request::SlashCommands {
            workspace: WorkspaceId(workspace),
            session: None,
            query: None,
        },
        Command::FanOut {
            project,
            prefix,
            prompt,
            agents,
            base,
        } => Request::FanOut {
            project: ProjectName(project),
            branch_prefix: prefix,
            base,
            prompt,
            attempts: agents
                .into_iter()
                .map(|agent| match agent.split_once(':') {
                    Some((agent, model)) => Attempt {
                        agent: agent.to_string(),
                        model: Some(model.to_string()),
                        account: None,
                    },
                    None => Attempt {
                        agent,
                        model: None,
                        account: None,
                    },
                })
                .collect(),
        },
        Command::Search { workspace, query } => Request::SearchContent {
            workspace: WorkspaceId(workspace),
            query,
            limit: None,
        },
        Command::Show { workspace, path } => Request::ReadFile {
            workspace: WorkspaceId(workspace),
            path,
        },
        Command::OpenEditor {
            workspace,
            path,
            line,
        } => Request::OpenExternalEditor {
            workspace: WorkspaceId(workspace),
            path,
            line,
        },
        Command::Save {
            workspace,
            path,
            expected_revision,
            text,
        } => {
            let text = match text {
                Some(text) => text,
                None => {
                    use std::io::Read as _;
                    let mut text = String::new();
                    std::io::stdin()
                        .read_to_string(&mut text)
                        .context("reading replacement text from stdin")?;
                    text
                }
            };
            Request::WriteFile {
                workspace: WorkspaceId(workspace),
                path,
                text,
                expected_revision,
            }
        }
        Command::Attach { path } => {
            use base64::Engine as _;
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            Request::UploadAttachment {
                // The name is what the reader of a transcript sees; the daemon
                // never uses it as a path component.
                name: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string()),
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            }
        }
        Command::AttachmentImage { reference } => Request::ReadAttachmentImage { reference },
        Command::Files {
            workspace,
            query,
            limit,
        } => Request::WorkspaceFiles {
            workspace: WorkspaceId(workspace),
            query,
            limit,
        },
        Command::Similar {
            query: Some(query),
            project,
            limit,
        } => Request::SearchSimilar {
            query,
            project: project.map(ProjectName),
            limit,
        },
        Command::Similar { query: None, .. } => Request::SimilarState,
        Command::Review(ReviewCommand::Add {
            workspace,
            path,
            text,
            line,
            end_line,
        }) => Request::AddReviewComment {
            workspace: WorkspaceId(workspace),
            path,
            line,
            end_line,
            side: ginka_protocol::DiffSide::New,
            text,
        },
        Command::Review(ReviewCommand::List { workspace }) => Request::ListReviewComments {
            workspace: WorkspaceId(workspace),
        },
        Command::Review(ReviewCommand::Remove { comment }) => {
            Request::RemoveReviewComment { comment }
        }
        Command::Review(ReviewCommand::Send { workspace, session }) => {
            Request::SendReviewComments {
                workspace: WorkspaceId(workspace),
                session: SessionId(session),
            }
        }
        Command::Stage {
            workspace,
            path,
            undo,
        } => Request::StageFile {
            workspace: WorkspaceId(workspace),
            path,
            staged: !undo,
        },
        Command::StageHunk {
            workspace,
            path,
            header,
            undo,
        } => Request::StageHunk {
            workspace: WorkspaceId(workspace),
            path,
            header,
            staged: !undo,
        },
        Command::RevertHunk {
            workspace,
            path,
            header,
        } => Request::RevertHunk {
            workspace: WorkspaceId(workspace),
            path,
            header,
        },
        Command::ImageDiff {
            workspace,
            path,
            staged,
            commit,
            ..
        } => Request::ImageDiff {
            workspace: WorkspaceId(workspace),
            source: match (staged, commit) {
                (_, Some(commit)) => ChangeSource::Commit { commit },
                (true, None) => ChangeSource::Staged,
                (false, None) => ChangeSource::Uncommitted,
            },
            path,
            old_path: None,
        },
        Command::McpServers {
            workspace,
            action: None,
        } => Request::ListMcpServers {
            workspace: workspace.map(WorkspaceId),
        },
        Command::McpServers {
            workspace,
            action:
                Some(McpServersAction::Add {
                    provider,
                    name,
                    scope,
                    url,
                    key,
                    key_header,
                    command,
                }),
        } => Request::AddMcpServer {
            workspace: workspace.map(WorkspaceId),
            spec: ginka_protocol::model::McpServerSpec {
                target: match url {
                    Some(url) => ginka_protocol::model::McpTarget::Url {
                        url,
                        headers: if key {
                            let asked = rust_i18n::t!("cli.mcp_servers.key.ask", server = name);
                            let key = ask_key(&asked)?;
                            let key = key.trim();
                            let (header, value) = match key_header {
                                Some(header) => (header, key.to_string()),
                                None => ("Authorization".into(), format!("Bearer {key}")),
                            };
                            anyhow::ensure!(
                                !key.is_empty(),
                                "{}",
                                rust_i18n::t!("cli.mcp_servers.key.none")
                            );
                            [(header, ApiKey::new(value))].into()
                        } else {
                            Default::default()
                        },
                    },
                    None => {
                        let mut command = command.into_iter();
                        ginka_protocol::model::McpTarget::Command {
                            program: command.next().unwrap_or_default(),
                            args: command.collect(),
                        }
                    }
                },
                name,
                provider,
                scope: mcp_scope(&scope)?,
            },
        },
        Command::McpServers {
            workspace,
            action:
                Some(McpServersAction::Remove {
                    provider,
                    name,
                    scope,
                }),
        } => Request::RemoveMcpServer {
            workspace: workspace.map(WorkspaceId),
            provider,
            name,
            scope: scope.as_deref().map(mcp_scope).transpose()?,
        },
        Command::Link {
            session,
            prompt,
            workspace,
            project,
            agent,
            model,
        } => Request::MakeLink {
            session: session.map(SessionId),
            prompt,
            workspace: workspace.map(WorkspaceId),
            project: project.map(ProjectName),
            agent,
            model,
        },
        Command::Prs {
            workspace,
            project,
            query,
            limit,
        } => Request::FindPullRequests {
            workspace: workspace.map(WorkspaceId),
            project: project.map(ProjectName),
            query: query.unwrap_or_default(),
            limit: Some(limit),
        },
        Command::Checks {
            workspace,
            fix: false,
            ..
        } => Request::PullRequestChecks {
            workspace: WorkspaceId(workspace),
        },
        Command::Checks {
            workspace,
            fix: true,
            agent,
        } => Request::FixFailingChecks {
            workspace: WorkspaceId(workspace),
            agent,
        },
        Command::WatchPr {
            workspace,
            off,
            session,
        } => Request::WatchPullRequest {
            workspace: WorkspaceId(workspace),
            watch: !off,
            session: session.map(SessionId),
        },
        Command::Stack(StackCommand::New { on, branch }) => Request::StackWorkspace {
            on: WorkspaceId(on),
            branch,
        },
        Command::Stack(StackCommand::Set { workspace, on }) => Request::SetStackedOn {
            workspace: WorkspaceId(workspace),
            on: Some(WorkspaceId(on)),
        },
        Command::Stack(StackCommand::Unset { workspace }) => Request::SetStackedOn {
            workspace: WorkspaceId(workspace),
            on: None,
        },
        Command::Stack(StackCommand::Restack { workspace, push }) => Request::Restack {
            workspace: WorkspaceId(workspace),
            push,
        },
        Command::Resolve { workspace, agent } => Request::ResolveConflicts {
            workspace: WorkspaceId(workspace),
            agent,
        },
        Command::Revert { workspace, path } => Request::RevertFile {
            workspace: WorkspaceId(workspace),
            path,
        },
        Command::Commit {
            workspace,
            message,
            staged,
            amend,
            paths,
            ..
        } => Request::Commit {
            workspace: WorkspaceId(workspace),
            message: match message {
                Some(message) => message,
                None if amend => String::new(),
                None => anyhow::bail!("a commit needs a message, or --generate"),
            },
            all: !staged,
            amend,
            paths,
        },
        Command::Push {
            workspace,
            force_with_lease,
        } => Request::Push {
            workspace: WorkspaceId(workspace),
            force_with_lease,
        },
        Command::Pull { workspace } => Request::Pull {
            workspace: WorkspaceId(workspace),
        },
        Command::Sync { workspace } => Request::Sync {
            workspace: WorkspaceId(workspace),
        },
        Command::Changes {
            workspace,
            staged,
            unstaged,
            since,
            turn,
            commit,
            branch,
            context,
            ..
        } => Request::WorkspaceChanges {
            workspace: WorkspaceId(workspace),
            context_lines: Some(context),
            source: match (staged, unstaged, since, turn) {
                _ if branch.is_some() => ChangeSource::Branch {
                    base: branch.filter(|base| !base.is_empty()),
                },
                _ if commit.is_some() => ChangeSource::Commit {
                    commit: commit.unwrap_or_default(),
                },
                (_, _, _, Some(checkpoint)) => ChangeSource::Turn {
                    checkpoint: CheckpointId(checkpoint),
                },
                (_, _, Some(checkpoint), None) => ChangeSource::SinceCheckpoint {
                    checkpoint: CheckpointId(checkpoint),
                },
                (true, false, None, None) => ChangeSource::Staged,
                (false, true, None, None) => ChangeSource::Unstaged,
                (false, false, None, None) => ChangeSource::Uncommitted,
                _ => unreachable!("clap rejects conflicting diff sources"),
            },
        },
        Command::Pr {
            workspace, draft, ..
        } => Request::CreatePullRequest {
            workspace: WorkspaceId(workspace),
            draft,
        },
        Command::Notes(NotesCommand::List {
            project,
            query,
            tag,
        }) => Request::ListNotes {
            project: project.map(ProjectName),
            query,
            tag,
        },
        // One note is the list read and filtered: the window never needs one
        // alone, so the daemon has no request for it.
        Command::Notes(NotesCommand::Show { .. }) => Request::ListNotes {
            project: None,
            query: None,
            tag: None,
        },
        Command::Notes(NotesCommand::Add {
            title,
            body,
            project,
            tags,
        }) => Request::SaveNote {
            id: None,
            project: project.map(ProjectName),
            title,
            body: body_or_stdin(body)?,
            tags: Some(tags),
        },
        Command::Notes(NotesCommand::Edit {
            id,
            title,
            body,
            tags,
            clear_tags,
        }) => Request::SaveNote {
            id: Some(id),
            project: None,
            title,
            body: body_or_stdin(body)?,
            tags: (clear_tags || !tags.is_empty()).then_some(tags),
        },
        Command::Notes(NotesCommand::Remove { id }) => Request::RemoveNote { id },
        Command::Settings(SettingsCommand::Show) => Request::DaemonSettings,
        Command::Settings(SettingsCommand::Providers) => Request::ListProviderSettings,
        Command::Settings(SettingsCommand::Provider {
            provider,
            enable,
            disable,
            program,
            clear_program,
        }) => Request::UpdateProviderSettings {
            provider: ProviderKind::parse(&provider)
                .ok_or_else(|| anyhow::anyhow!("unknown provider: {provider}"))?,
            enabled: if enable {
                Some(true)
            } else if disable {
                Some(false)
            } else {
                None
            },
            program,
            clear_program,
        },
        Command::Settings(SettingsCommand::Price {
            model,
            input,
            output,
            cache_read,
            cache_write,
            same_as,
            clear: _,
        }) => Request::SetModelPrice {
            model,
            price: input
                .zip(output)
                .map(|(input, output)| ginka_protocol::model::ModelPrice {
                    input,
                    output,
                    cache_read,
                    cache_write,
                }),
            same_as,
        },
        Command::Settings(SettingsCommand::Model {
            agent,
            model,
            remove,
        }) => Request::SetAddedModel {
            agent,
            model,
            added: !remove,
        },
        Command::Settings(SettingsCommand::Favorite {
            agent,
            model,
            remove,
        }) => Request::SetFavoriteModel {
            agent,
            model,
            favorite: !remove,
        },
        Command::Settings(SettingsCommand::Set { key, value }) => Request::UpdateDaemonSettings {
            key,
            value: if serde_json::from_str::<serde_json::Value>(&value).is_ok() {
                value
            } else {
                serde_json::Value::String(value).to_string()
            },
        },
        Command::Terminal(TerminalCommand::List { workspace }) => Request::WorkspaceTerminals {
            workspace: WorkspaceId(workspace),
        },
        Command::Terminal(TerminalCommand::Open { workspace }) => Request::OpenTerminal {
            workspace: WorkspaceId(workspace),
            rows: 24,
            cols: 100,
        },
        Command::Terminal(TerminalCommand::Send {
            terminal,
            text,
            no_enter,
        }) => Request::WriteTerminal {
            terminal: TerminalId(terminal),
            data: if no_enter { text } else { format!("{text}\r") },
        },
        Command::Terminal(TerminalCommand::Read { terminal }) => Request::TerminalHistory {
            terminal: TerminalId(terminal),
        },
        Command::Terminal(TerminalCommand::Close { terminal }) => Request::CloseTerminal {
            terminal: TerminalId(terminal),
        },
        Command::Cron(CronCommand::List { project }) => Request::ListCronJobs {
            project: project.map(ProjectName),
        },
        Command::Cron(CronCommand::Add {
            project,
            name,
            schedule,
            at,
            shell,
            prompt,
            agent,
            session,
            workspace,
            precheck,
            disabled,
        }) => {
            if prompt.is_some() && agent.is_none() && session.is_none() {
                anyhow::bail!("a scheduled prompt needs --agent, or --session to continue one");
            }
            let (via, body) = match (shell, prompt) {
                (Some(shell), _) => (ginka_protocol::model::CronVia::Terminal, shell),
                (None, Some(prompt)) => (ginka_protocol::model::CronVia::Chat, prompt),
                (None, None) => unreachable!("clap requires one of --shell and --prompt"),
            };
            Request::SaveCronJob {
                id: None,
                project: ProjectName(project),
                workspace: workspace.map(WorkspaceId),
                session: session.map(ginka_protocol::SessionId),
                name,
                schedule: at.map_or_else(
                    || schedule.expect("clap requires --schedule or --at"),
                    |at| format!("@once {at}"),
                ),
                via,
                agent,
                body,
                precheck,
                enabled: !disabled,
            }
        }
        Command::Cron(CronCommand::Remove { id }) => Request::RemoveCronJob { id },
        Command::Cron(CronCommand::Run { id }) => Request::RunCronJob { id },
        Command::Cron(CronCommand::Runs { id, limit }) => Request::CronRuns { id, limit },
        Command::Tickets(TicketsCommand::List { workspace, all }) => Request::ListTickets {
            workspace: workspace.map(WorkspaceId),
            all,
        },
        Command::Tickets(TicketsCommand::Raise {
            workspace,
            title,
            summary,
            prompt,
            from,
        }) => Request::RaiseTicket {
            workspace: Some(WorkspaceId(workspace)),
            from_session: from.map(SessionId),
            title,
            summary,
            prompt: body_or_stdin(prompt)?,
        },
        Command::Tickets(TicketsCommand::Start {
            ticket,
            agent,
            branch,
        }) => Request::StartTicket {
            ticket,
            agent,
            branch,
        },
        Command::Tickets(TicketsCommand::Dismiss { ticket }) => Request::DismissTicket { ticket },
        Command::Quick(QuickCommand::List { project }) => Request::ListQuickCommands {
            project: project.map(ProjectName),
        },
        Command::Quick(QuickCommand::Add {
            name,
            shell,
            prompt,
            project,
        }) => {
            let (kind, body) = match (shell, prompt) {
                (Some(shell), _) => (ginka_protocol::model::QuickCommandKind::Shell, shell),
                (None, Some(prompt)) => (ginka_protocol::model::QuickCommandKind::Prompt, prompt),
                (None, None) => unreachable!("clap requires one of --shell and --prompt"),
            };
            Request::SaveQuickCommand {
                id: None,
                project: project.map(ProjectName),
                name,
                kind,
                body,
            }
        }
        Command::Quick(QuickCommand::Remove { id }) => Request::RemoveQuickCommand { id },
        Command::Quick(QuickCommand::Run { workspace, id }) => Request::RunQuickCommand {
            workspace: WorkspaceId(workspace),
            id,
            rows: 24,
            cols: 100,
        },
        Command::History { workspace, limit } => Request::WorkspaceHistory {
            workspace: WorkspaceId(workspace),
            limit: Some(limit),
        },
        Command::Session(SessionCommand::List { workspace }) => Request::ListSessions {
            workspace: workspace.map(WorkspaceId),
            origin: None,
        },
        Command::Session(SessionCommand::Start {
            workspace,
            prompt,
            agent,
            model,
            reasoning_effort,
            service_tier,
            account,
            access,
        }) => Request::StartSession {
            workspace: WorkspaceId(workspace),
            agent,
            prompt,
            model,
            reasoning_effort,
            service_tier,
            account: account.map(AccountId),
            access_mode: access,
            origin: None,
        },
        Command::Session(SessionCommand::Send {
            session,
            text,
            from: None,
        }) => Request::SendMessage {
            session: SessionId(session),
            text,
        },
        Command::Session(SessionCommand::Send {
            session,
            text,
            from: Some(from),
        }) => Request::MessageSession {
            from: SessionId(from),
            to: SessionId(session),
            text,
        },
        Command::Session(SessionCommand::Queue { session }) => Request::QueuedMessages {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::QueueEdit { session, id, text }) => {
            Request::EditQueuedMessage {
                session: SessionId(session),
                id,
                text,
            }
        }
        Command::Session(SessionCommand::QueueRemove { session, id }) => {
            Request::RemoveQueuedMessage {
                session: SessionId(session),
                id,
            }
        }
        Command::Session(SessionCommand::QueueMove { session, id, index }) => {
            Request::MoveQueuedMessage {
                session: SessionId(session),
                id,
                index,
            }
        }
        Command::Session(SessionCommand::QueueSendNow { session, id }) => {
            Request::SendQueuedMessageNow {
                session: SessionId(session),
                id,
            }
        }
        Command::Session(SessionCommand::Edit { session, seq, text }) => Request::EditPrompt {
            session: SessionId(session),
            seq,
            text,
        },
        Command::Session(SessionCommand::QueueAdd { session, text }) => Request::QueueMessage {
            session: SessionId(session),
            text,
        },
        Command::Session(SessionCommand::QueueInterrupt { session, id }) => {
            Request::InterruptWithQueuedMessage {
                session: SessionId(session),
                id,
            }
        }
        Command::Session(SessionCommand::QueuePause { session, resume }) => {
            Request::SetQueuePaused {
                session: SessionId(session),
                paused: !resume,
            }
        }
        Command::Session(SessionCommand::QueueClear { session }) => Request::ClearQueue {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::Compact { session }) => Request::CompactSession {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::Respond {
            session,
            request_id,
            response,
            answer,
            skip,
        }) => Request::RespondToAgent {
            session: SessionId(session),
            request_id,
            response: match response {
                Some(words) => words,
                None if skip => ginka_protocol::question::Answers::default().encode(),
                None => ginka_cli_format::answers(&answer)?.encode(),
            },
        },
        Command::Session(SessionCommand::Options {
            session,
            model,
            reasoning_effort,
            service_tier,
        }) => Request::UpdateSessionOptions {
            session: SessionId(session),
            model,
            reasoning_effort,
            service_tier,
        },
        Command::Session(SessionCommand::Access { session, mode }) => Request::SetSessionAccess {
            session: SessionId(session),
            access_mode: mode,
        },
        Command::Session(SessionCommand::Cancel { session }) => Request::CancelSession {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::Rename { session, title }) => Request::RenameSession {
            session: SessionId(session),
            title,
        },
        Command::Session(SessionCommand::Remove { session }) => Request::RemoveSession {
            session: SessionId(session),
        },
        Command::Session(SessionCommand::Cli { workspace }) => Request::CliSessions {
            workspace: WorkspaceId(workspace),
        },
        Command::Session(SessionCommand::Adopt {
            workspace,
            agent,
            id,
        }) => Request::AdoptCliSession {
            workspace: WorkspaceId(workspace),
            agent,
            vendor_session_id: id,
        },
        Command::Session(SessionCommand::Fork {
            session,
            after,
            agent,
            model,
            account,
        }) => Request::ForkSession {
            session: SessionId(session),
            after,
            agent,
            model,
            account: account.map(AccountId),
        },
        Command::Session(SessionCommand::Search { query, workspace }) => Request::SearchSessions {
            workspace: workspace.map(WorkspaceId),
            query,
            limit: None,
        },
        Command::Session(SessionCommand::Log { session, after }) => Request::SessionTranscript {
            session: SessionId(session),
            after,
            limit: None,
        },

        Command::Approval(ApprovalCommand::List { project }) => Request::ListApprovals {
            project: project.map(ProjectName),
        },
        Command::Approval(ApprovalCommand::Forget { id }) => Request::ForgetApproval { id },
        Command::Checkpoint(CheckpointCommand::List { workspace }) => Request::ListCheckpoints {
            workspace: WorkspaceId(workspace),
        },
        Command::Checkpoint(CheckpointCommand::Undo { checkpoint }) => Request::UndoTurn {
            checkpoint: CheckpointId(checkpoint),
        },
        Command::Checkpoint(CheckpointCommand::Restore { checkpoint }) => {
            Request::RestoreCheckpoint {
                checkpoint: CheckpointId(checkpoint),
            }
        }

        // Handled before this point, without a daemon.
        // Not one request each: handled in `main` before this is reached.
        Command::Doctor
        | Command::Daemon(_)
        | Command::Mcp
        | Command::Host(_)
        | Command::Session(SessionCommand::Wait { .. })
        | Command::Session(SessionCommand::Suggest { .. })
        | Command::Tui { .. }
        | Command::Workspace(WorkspaceCommand::Index { .. }) => unreachable!("handled in main"),
    })
}

/// Ask the daemon for a commit message, wait for it to arrive as an event,
/// then commit with it.
///
/// The event stream is opened before the request is sent, so the answer
/// cannot land in the gap between them.
/// Read a scope word: user, project or local.
fn mcp_scope(word: &str) -> Result<ginka_protocol::model::McpScope> {
    Ok(match word {
        "user" => ginka_protocol::model::McpScope::User,
        "project" => ginka_protocol::model::McpScope::Project,
        "local" => ginka_protocol::model::McpScope::Local,
        other => anyhow::bail!("{other} is not a scope: user, project or local"),
    })
}

/// `ginka commit --fix-with-agent`: commit, and if git or a hook refuses,
/// hand the refusal to the workspace's agent instead of only printing it.
fn commit_or_hand_over(
    daemon: &Discovery,
    workspace: &str,
    message: String,
    staged: bool,
    amend: bool,
    json: bool,
) -> Result<()> {
    let workspace = WorkspaceId(workspace.to_string());
    let response = smol::block_on(async {
        let client = connect(daemon).await?;
        match client
            .request(Request::Commit {
                workspace: workspace.clone(),
                message: message.clone(),
                all: !staged,
                amend,
                paths: Vec::new(),
            })
            .await
        {
            Ok(response) => anyhow::Ok(response),
            Err(refusal) => {
                eprintln!("{}", refusal.message);
                client
                    .request(Request::FixCommitFailure {
                        workspace,
                        message,
                        output: refusal.message,
                        agent: None,
                    })
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))
            }
        }
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        if let Response::Session { session } = &response {
            eprintln!(
                "{}",
                rust_i18n::t!("cli.commit.handed_over", session = session.id.0.clone())
            );
        }
        print(response, false);
    }
    Ok(())
}

/// `ginka agents --check-updates`: ask, wait for the pushed answer, and
/// print each agent's installed and latest version and how to update.
/// Print the models each installed agent offers, one per line.
fn agent_models(daemon: &Discovery) -> Result<()> {
    let response = smol::block_on(async {
        let client = connect(daemon).await?;
        client
            .request(Request::ListAgents)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
    })?;
    let Response::Agents { agents } = response else {
        anyhow::bail!("the daemon did not list the agents");
    };
    for agent in agents.iter().filter(|agent| agent.installed) {
        if agent.models.is_empty() {
            println!("{}\t{}", agent.id, rust_i18n::t!("cli.agents.no_models"));
        }
        for model in &agent.models {
            let efforts: Vec<&str> = model
                .reasoning_efforts
                .iter()
                .map(|effort| effort.id.as_str())
                .collect();
            let note = [
                (model.is_default, "cli.agents.default_model"),
                (model.added, "cli.agents.added_model"),
                (model.favorite, "cli.agents.favorite_model"),
            ]
            .into_iter()
            .filter(|(applies, _)| *applies)
            .map(|(_, key)| rust_i18n::t!(key).to_string())
            .collect::<Vec<_>>()
            .join(", ");
            println!(
                "{}\t{}\t{}\t{}\t{note}",
                agent.id,
                model.id,
                model.label,
                efforts.join(",")
            );
        }
    }
    Ok(())
}

fn agent_updates(daemon: &Discovery, json: bool) -> Result<()> {
    let updates = smol::block_on(async {
        let client = connect(daemon).await?;
        let events = client.events();
        client
            .request(Request::CheckAgentUpdates)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        loop {
            let event = events
                .recv()
                .await
                .context("the daemon closed the connection before answering")?;
            if let ginka_protocol::event::DaemonEvent::AgentUpdatesChecked { updates } =
                event.payload
            {
                break anyhow::Ok(updates);
            }
        }
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&updates)?);
        return Ok(());
    }
    for update in updates {
        let verdict = if update.update_available {
            rust_i18n::t!("cli.agents.update_available", command = update.command).to_string()
        } else if update.latest.is_some() {
            rust_i18n::t!("cli.agents.up_to_date").to_string()
        } else {
            rust_i18n::t!("cli.agents.unknown_latest").to_string()
        };
        println!(
            "{}\t{}\t{}\t{verdict}",
            update.agent,
            update.installed.unwrap_or_else(|| "?".into()),
            update.latest.unwrap_or_else(|| "?".into())
        );
    }
    Ok(())
}

/// `ginka pr --generate`: ask, then wait for the pushed outcome and print
/// the pull request's address.
fn pull_request_generated(
    daemon: &Discovery,
    workspace: &str,
    draft: bool,
    agent: Option<String>,
    json: bool,
) -> Result<()> {
    let workspace = WorkspaceId(workspace.to_string());
    let url = smol::block_on(async {
        let client = connect(daemon).await?;
        let events = client.events();
        client
            .request(Request::CreateGeneratedPullRequest {
                workspace: workspace.clone(),
                draft,
                agent,
            })
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        loop {
            let event = events
                .recv()
                .await
                .context("the daemon closed the connection before answering")?;
            if let ginka_protocol::event::DaemonEvent::PullRequestOpened {
                workspace: done,
                url,
                error,
            } = event.payload
                && done == workspace
            {
                break url.ok_or_else(|| {
                    anyhow::anyhow!(error.unwrap_or_else(|| "no pull request was opened".into()))
                });
            }
        }
    })?;
    if json {
        println!("{}", serde_json::json!({ "url": url }));
    } else {
        println!("{url}");
    }
    Ok(())
}

fn commit_generated(
    daemon: &Discovery,
    workspace: &str,
    staged: bool,
    agent: Option<String>,
    selected_paths: Vec<String>,
    json: bool,
) -> Result<()> {
    let workspace = WorkspaceId(workspace.to_string());
    let response = smol::block_on(async {
        let client = connect(daemon).await?;
        let message = client
            .generate_commit_message(workspace.clone(), agent, staged, selected_paths.clone())
            .await?;
        eprintln!("{}", message.trim_end());
        client
            .request(Request::Commit {
                workspace,
                message,
                all: !staged,
                amend: false,
                paths: selected_paths,
            })
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        print(response, false);
    }
    Ok(())
}

/// Run `zg index` in a workspace, here, so the next agent started in it is
/// handed zvec-grep's server (`ginka-core::tools`).
fn workspace_index(daemon: &Discovery, workspace: &str) -> Result<()> {
    let worktree = smol::block_on(async {
        let client = connect(daemon).await?;
        match client
            .request(Request::ListWorkspaces { project: None })
            .await
        {
            Ok(Response::Workspaces { workspaces }) => workspaces
                .into_iter()
                .find(|summary| summary.id().0 == workspace)
                .map(|summary| summary.worktree.path)
                .ok_or_else(|| anyhow::anyhow!("no workspace named {workspace}")),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    let status = std::process::Command::new("zg")
        .arg("index")
        .current_dir(&worktree)
        .status()
        .context(rust_i18n::t!("cli.index.no_zg").to_string())?;
    if !status.success() {
        anyhow::bail!("zg index exited with {status}");
    }
    println!("{}", rust_i18n::t!("cli.index.done"));
    Ok(())
}

/// `--access` as clap reads it: the four words, with the vendors' nearest
/// spellings accepted and the rest named in the refusal.
fn parse_access(text: &str) -> Result<ginka_protocol::AccessMode, String> {
    ginka_protocol::AccessMode::parse(text)
        .ok_or_else(|| format!("expected read-only, ask, auto or full, not {text:?}"))
}

/// Where state lives and whether it is healthy.
///
/// This is the command someone runs when something is wrong, so it reads the
/// state directly rather than through the daemon: a daemon that will not start
/// is exactly what it has to be able to report.
fn doctor(paths: &Paths) -> Result<()> {
    println!("root          {}", paths.root().display());
    println!("database      {}", paths.database().display());

    let conn = ginka_core::db::open(&paths.database())?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    println!("schema        v{version}");

    let app: settings::AppSettings = settings::load(&paths.app_settings());
    println!("appearance    {:?}", app.appearance);
    println!("projects      {}", project::list_projects(&conn)?.len());
    println!("daemon        {}", describe_daemon(paths));

    // What Ginka leans on, asked directly: a missing `git` or `gh` explains
    // more failures than anything in the state directory.
    use ginka_core::driver::probe;
    let tool = |name: &str, missing: &str| {
        let found = probe::probe(std::path::Path::new(name));
        match (found.installed, found.version) {
            (true, Some(version)) => version,
            (true, None) => rust_i18n::t!("cli.doctor.found").to_string(),
            (false, _) => missing.to_string(),
        }
    };
    println!(
        "git           {}",
        tool("git", &rust_i18n::t!("cli.doctor.git_missing"))
    );
    println!(
        "gh            {}",
        tool("gh", &rust_i18n::t!("cli.doctor.gh_missing"))
    );
    let daemon_settings: settings::DaemonSettings = settings::load(&paths.daemon_settings());
    let registry = ginka_core::driver::Registry::from_settings(&daemon_settings);
    for agent in probe::probe_all(&registry) {
        let state = match (agent.installed, agent.version) {
            (true, Some(version)) => format!("{version}  {}", agent.program),
            (true, None) => agent.program,
            (false, _) => rust_i18n::t!("cli.doctor.agent_missing").to_string(),
        };
        // At least one space after the label, however long the agent's id.
        println!("{:<13} {state}", format!("agent {}", agent.id));
    }
    Ok(())
}

fn daemon(paths: &Paths, discovery: &Discovery, command: DaemonCommand, json: bool) -> Result<()> {
    match command {
        DaemonCommand::Stdio => stdio(discovery),
        // Another machine's handshake file cannot be read from here, and
        // connecting to ask starts a daemon, so this says how that went.
        DaemonCommand::Status if !discovery.location().allows_local_paths() => {
            let client = smol::block_on(discovery.connect_existing(None))?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"version": client.daemon_version()})
                );
            } else {
                println!(
                    "{}",
                    rust_i18n::t!("cli.daemon.listening", version = client.daemon_version())
                );
            }
            Ok(())
        }
        DaemonCommand::Status => {
            if json {
                println!("{}", serde_json::to_string_pretty(&discovery.published())?);
            } else {
                println!("{}", describe_daemon(paths));
            }
            Ok(())
        }
        DaemonCommand::Start => {
            let client = smol::block_on(discovery.connect(None))?;
            println!(
                "{}",
                rust_i18n::t!("cli.daemon.listening", version = client.daemon_version())
            );
            Ok(())
        }
        DaemonCommand::Stop => smol::block_on(async {
            match discovery.connect_existing(None).await {
                Ok(client) => {
                    match client.request(Request::Shutdown).await {
                        Ok(_) => {}
                        // The daemon going is the thing that was asked for, and
                        // it may go before its answer is read. What would be a
                        // failure for any other request is the outcome here.
                        Err(error) if error.code == "failed" => {
                            tracing_stop_noted(&error.message);
                        }
                        Err(error) => return Err(anyhow::anyhow!("{error}")),
                    }
                    println!("{}", rust_i18n::t!("cli.daemon.stopping"));
                    Ok(())
                }
                // Nothing to stop is the state the user asked for.
                Err(_) => {
                    println!("{}", rust_i18n::t!("cli.daemon.none"));
                    Ok(())
                }
            }
        }),
    }
}

/// Join stdin and stdout to this machine's daemon.
///
/// The far end of `ginka-client::ssh`: one line with the handshake, then the
/// socket's bytes as they are. Two plain threads, because that is all it is.
fn stdio(discovery: &Discovery) -> Result<()> {
    use std::io::{Read as _, Write as _};
    // Connecting is what starts a daemon, or replaces one from an older build.
    drop(smol::block_on(discovery.connect(None))?);
    let handshake = discovery
        .published()
        .context("the daemon withdrew before it could be reached")?;
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", handshake.port))?;
    let mut output = std::io::stdout().lock();
    writeln!(
        output,
        "{}{}",
        ginka_client::ssh::STDIO_PREFIX,
        serde_json::to_string(&handshake)?
    )?;
    output.flush()?;

    let mut upstream = socket.try_clone()?;
    std::thread::spawn(move || {
        std::io::copy(&mut std::io::stdin().lock(), &mut upstream).ok();
        // The client has gone; closing the socket ends the other half too.
        upstream.shutdown(std::net::Shutdown::Both).ok();
    });
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = match socket.read(&mut buffer) {
            Ok(0) | Err(_) => return Ok(()),
            Ok(read) => read,
        };
        // Flushed every time: stdout holds back what has no newline in it.
        if output
            .write_all(&buffer[..read])
            .and_then(|()| output.flush())
            .is_err()
        {
            return Ok(());
        }
    }
}

/// Wait for an agent to stop working, and print its last words.
fn session_wait(daemon: &Discovery, session: &str, timeout: u64, json: bool) -> Result<()> {
    let outcome = smol::block_on(async {
        connect(daemon)
            .await?
            .wait_for_session(
                &SessionId(session.to_string()),
                std::time::Duration::from_secs(timeout),
            )
            .await
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", outcome.session.state.as_str());
        if let Some(reply) = &outcome.reply {
            println!("\n{reply}");
        }
    }
    if !outcome.done {
        anyhow::bail!("{}", rust_i18n::t!("cli.session.still_working"));
    }
    Ok(())
}

/// Print what the user might say next in a session.
fn session_suggest(daemon: &Discovery, session: &str, json: bool) -> Result<()> {
    let text = smol::block_on(async {
        connect(daemon)
            .await?
            .suggest_prompt(SessionId(session.to_string()))
            .await
    })?;
    if json {
        println!("{}", serde_json::json!({ "text": text }));
    } else if let Some(text) = text {
        println!("{text}");
    }
    Ok(())
}

/// Note a connection that ended while the daemon was stopping.
///
/// Not an error: the daemon is meant to be gone, and whether its last frame
/// arrived first is not something the user asked about.
fn tracing_stop_noted(why: &str) {
    tracing::debug!(why, "the daemon went before answering");
}

fn describe_daemon(paths: &Paths) -> String {
    match Discovery::new(paths.daemon_handshake()).published() {
        Some(handshake) => rust_i18n::t!(
            "cli.daemon.running",
            pid = handshake.pid,
            port = handshake.port,
            version = handshake.version
        )
        .to_string(),
        None => rust_i18n::t!("cli.daemon.stopped").to_string(),
    }
}

/// Print a response as a person reads it.
/// What the cleanup rule is set to, and what it makes of each workspace.
fn print_cleanup(days: u32, workspaces: &[ginka_protocol::model::CleanupCandidate]) {
    if days == 0 {
        println!("{}", rust_i18n::t!("cli.cleanup.off"));
    } else {
        println!("{}", rust_i18n::t!("cli.cleanup.on", days = days));
    }
    let now = chrono::Utc::now().timestamp();
    for found in workspaces {
        let verdict = match (&found.kept, found.due_at) {
            (Some(reason), _) => rust_i18n::t!("cli.cleanup.kept", reason = reason),
            (None, None) => rust_i18n::t!("cli.cleanup.could_go"),
            (None, Some(due)) if due <= now => rust_i18n::t!("cli.cleanup.due"),
            (None, Some(due)) => {
                let days = (due - now + 24 * 60 * 60 - 1) / (24 * 60 * 60);
                rust_i18n::t!("cli.cleanup.goes_in", days = days)
            }
        };
        println!("{:<32} {verdict}", found.workspace.0);
    }
}

fn print(response: Response, patch: bool) {
    match response {
        Response::Ack => println!("{}", rust_i18n::t!("cli.done")),
        Response::RegistryAgents { agents, .. } => print_registry_agents(&agents),
        Response::Projects { projects } => print_projects(&projects),
        Response::Project { project } => print_projects(std::slice::from_ref(&project)),
        Response::ProjectSetup { setups } => print_setups(&setups),
        Response::Workspaces { workspaces } => print_workspaces(&workspaces),
        Response::WorkspaceFolders { folders } => {
            if folders.is_empty() {
                println!("{}", rust_i18n::t!("cli.folders.empty"));
            }
            for folder in folders {
                println!(
                    "{}",
                    rust_i18n::t!(
                        "cli.folders.row",
                        name = folder.name,
                        active = folder.active,
                        archived = folder.archived
                    )
                );
            }
        }
        Response::Cleanup { days, workspaces } => print_cleanup(days, &workspaces),
        Response::Workspace { workspace } => print_workspaces(std::slice::from_ref(&workspace)),
        Response::Agents { agents } => print_agents(&agents),
        Response::Machine { machine } => println!("{}", machine.summary()),
        Response::Accounts { accounts } => print_accounts(&accounts, &[]),
        Response::Connectors { connectors } => print_connectors(&connectors),
        Response::PullRequest { url } | Response::Published { url } => println!("{url}"),
        Response::Restacked { outcome } => {
            if outcome == Default::default() {
                println!("{}", rust_i18n::t!("cli.restacked.level"));
            }
            for moved in &outcome.moved {
                println!(
                    "{}",
                    rust_i18n::t!(
                        "cli.restacked.moved",
                        workspace = moved.workspace,
                        onto = moved.onto
                    )
                );
            }
            for pushed in &outcome.pushed {
                println!(
                    "{}",
                    rust_i18n::t!("cli.restacked.pushed", workspace = pushed)
                );
            }
            if let Some(stopped) = &outcome.stopped {
                println!(
                    "{}",
                    rust_i18n::t!(
                        "cli.restacked.stopped",
                        workspace = stopped.workspace,
                        files = stopped.paths.join(", ")
                    )
                );
            }
            if let Some(problem) = outcome.problem {
                println!("{problem}");
            }
        }
        Response::Synced { pulled, pushed } => match (pulled, pushed) {
            (false, false) => println!("already in step with the remote"),
            (true, false) => println!("pulled"),
            (false, true) => println!("pushed"),
            (true, true) => println!("pulled and pushed"),
        },
        Response::Notes { notes } => {
            if notes.is_empty() {
                println!("{}", rust_i18n::t!("cli.notes.empty"));
            }
            for note in notes {
                println!(
                    "{}  {:<12} {}{}",
                    note.id,
                    note.project.map(|project| project.0).unwrap_or_default(),
                    note.title,
                    if note.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" [{}]", note.tags.join(", "))
                    }
                );
            }
        }
        Response::Note { note } => println!("{}", note.id),
        Response::Tickets { tickets } => {
            if tickets.is_empty() {
                println!("{}", rust_i18n::t!("cli.tickets.empty"));
            }
            for ticket in tickets {
                println!(
                    "{}  {:<9} {:<24} {}",
                    ticket.id,
                    ticket.state.as_str(),
                    ticket.workspace.0,
                    ticket.title
                );
            }
        }
        Response::Ticket { ticket } => println!("{}", ticket.id),
        Response::QuickCommands { commands } => {
            for command in commands {
                println!(
                    "{}  {:<6} {:<12} {:<20} {}",
                    command.id,
                    command.kind.as_str(),
                    command
                        .project
                        .map(|project| project.0)
                        .unwrap_or_else(|| "*".into()),
                    command.name,
                    command.body.replace(['\r', '\n'], " ")
                );
            }
        }
        Response::QuickCommand { command } => println!("{}", command.id),
        Response::DaemonSettings { json } => println!("{json}"),
        Response::ProviderSettings { providers } => {
            for provider in providers {
                println!(
                    "{:<10} {:<8} {}",
                    provider.provider.as_str(),
                    if provider.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    provider.program.unwrap_or_default()
                );
            }
        }
        Response::BrowserPage { page } if !page.images.is_empty() => {
            for image in page.images {
                println!("data:{};base64,{}", image.media_type, image.data_base64);
            }
        }
        Response::BrowserPage { page } => match page.value {
            Some(value) => println!("{value}"),
            None => println!(
                "{}\n{}\n{}×{}\n\n{}",
                page.title, page.url, page.width, page.height, page.text
            ),
        },
        Response::BrowserSuggestions { pages } => {
            for page in pages {
                println!(
                    "{:>4}  {}  {}",
                    page.visits,
                    page.url,
                    page.title.unwrap_or_default()
                );
            }
        }
        Response::BundledSkillsInstalled { results } => {
            for result in results {
                println!("{:<10} {}", result.outcome, result.path);
            }
        }
        Response::CronJobs { jobs } => {
            for job in &jobs {
                print_cron_job(job);
            }
        }
        Response::CronJob { job } => print_cron_job(&job),
        Response::CronRuns { runs } => {
            for run in runs {
                println!(
                    "{}  {:<8} {}",
                    format_time(run.started_at),
                    run.outcome.as_str(),
                    run.detail.unwrap_or_default()
                );
            }
        }
        Response::Account { account } => print_accounts(std::slice::from_ref(&account), &[]),
        Response::PlanUsage { snapshot } => match snapshot {
            Some(snapshot) => print_plans(std::slice::from_ref(&snapshot)),
            None => println!("{}", rust_i18n::t!("cli.plan.unanswered")),
        },
        Response::ResetCredit { outcome, snapshot } => {
            use ginka_protocol::model::ResetOutcome;
            let said = match outcome {
                ResetOutcome::Reset => rust_i18n::t!("account.reset.done"),
                ResetOutcome::NothingToReset => rust_i18n::t!("account.reset.nothing"),
                ResetOutcome::NoCredit => rust_i18n::t!("account.reset.none"),
            };
            println!("{said}");
            print_plans(snapshot.as_slice());
        }
        Response::Sessions { sessions } => print_sessions(&sessions),
        Response::SessionMatches { matches } => print_matches(&matches),
        Response::CliSessions { sessions } => print_cli_sessions(&sessions),
        Response::CliDirectories { directories } => print_cli_directories(&directories),
        Response::CliImported { sessions, failed } => print_imported(sessions.len(), failed),
        Response::CliSynced { added } => {
            println!("{}", rust_i18n::t!("cli.session.synced", count = added))
        }
        Response::ResumeCommand { command } => println!("{}", command.shell_line()),
        Response::Session { session } => print_sessions(std::slice::from_ref(&session)),
        Response::SessionOptionsApplied { session, outcome } => {
            print_sessions(std::slice::from_ref(&session));
            let key = if outcome.absorbed() {
                "cli.session.options.absorbed"
            } else {
                "cli.session.options.restart"
            };
            eprintln!("{}", rust_i18n::t!(key));
        }
        Response::FannedOut { started, failed } => {
            print_sessions(&started);
            // On stderr: the sessions that did start are the answer, and a
            // script reading stdout should not have to filter complaints out
            // of it.
            for problem in failed {
                eprintln!("{problem}");
            }
        }
        Response::Checkpoints { checkpoints } => print_checkpoints(&checkpoints),
        Response::Changes { changes } => print_changes(&changes, patch),
        // Written to files by `write_image_sides` before printing; here only
        // when there was nowhere to write them.
        Response::ImageDiff { before, after } => {
            for (name, side) in [("before", before), ("after", after)] {
                println!(
                    "{name}\t{}",
                    side.map(|image| image.media_type)
                        .unwrap_or_else(|| rust_i18n::t!("cli.image_diff.none").to_string())
                );
            }
        }
        Response::McpServers { servers } => {
            if servers.is_empty() {
                println!("{}", rust_i18n::t!("cli.mcp_servers.none"));
            }
            for server in servers {
                let scope = match server.scope {
                    ginka_protocol::model::McpScope::User => "user",
                    ginka_protocol::model::McpScope::Project => "project",
                    ginka_protocol::model::McpScope::Local => "local",
                };
                println!(
                    "{}\t{}\t{scope}\t{}",
                    server.provider,
                    server.name,
                    server.target.unwrap_or_default()
                );
            }
        }
        Response::Link { link } => println!("{link}"),
        // Only a window asks for this.
        Response::LinkTarget { target } => println!("{}", target.prompt.unwrap_or_default()),
        Response::PullRequests { found } => {
            if found.is_empty() {
                println!("{}", rust_i18n::t!("cli.prs.none"));
            }
            for entry in found {
                use ginka_protocol::model::PullRequestState;
                let state = match entry.pull_request.state {
                    PullRequestState::Open => "open",
                    PullRequestState::Draft => "draft",
                    PullRequestState::Merged => "merged",
                    PullRequestState::Closed => "closed",
                };
                println!(
                    "#{}\t{state}\t{}\t{}\t{}",
                    entry.pull_request.number, entry.title, entry.branch, entry.author
                );
            }
        }
        Response::Checks { checks } => {
            if checks.is_empty() {
                println!("{}", rust_i18n::t!("cli.checks.none"));
            }
            for check in checks {
                let state = match check.state {
                    ginka_protocol::model::CheckState::Passed => "pass",
                    ginka_protocol::model::CheckState::Failed => "FAIL",
                    ginka_protocol::model::CheckState::Pending => "pending",
                    ginka_protocol::model::CheckState::Skipped => "skipped",
                    ginka_protocol::model::CheckState::Cancelled => "cancelled",
                };
                let name = match &check.workflow {
                    Some(workflow) => format!("{workflow} / {}", check.name),
                    None => check.name.clone(),
                };
                println!("{state}\t{name}\t{}", check.link.unwrap_or_default());
            }
        }
        Response::History { commits } => {
            for commit in commits {
                println!(
                    "{}\t{}\t{}\t{}",
                    commit.id.chars().take(8).collect::<String>(),
                    commit.authored_at,
                    commit.author,
                    commit.summary
                );
            }
        }
        Response::Files { files } => {
            for file in files {
                println!("{}", file.path);
            }
        }
        Response::Draft { text } => println!("{text}"),
        Response::Approvals { approvals } => {
            for one in approvals {
                println!(
                    "{}\t{}\t{}\t{}",
                    one.id, one.project, one.agent, one.subject
                );
            }
        }
        // The reference and nothing else, so it can be interpolated straight
        // into the next command.
        Response::Attachment { attachment } => println!("{}", attachment.reference),
        Response::AttachmentImage { image } => {
            if let Some(image) = image {
                println!("data:{};base64,{}", image.media_type, image.data_base64);
            }
        }
        // A terminal is opened by a window, which is where it is typed into;
        // printing the id is all a script can do with one.
        // The file as it is: a viewer prints what is in it, and anything
        // added here would be something a pipe has to strip back out.
        Response::FileContent { file } => print!("{}", file.text),
        // `path:line: text`, which is what every other search prints and what
        // an editor knows how to open.
        Response::Matches { matches } => {
            for hit in matches {
                println!("{}:{}: {}", hit.path, hit.line, hit.text);
            }
        }
        Response::WorkspaceMatches { files, matches } => {
            for hit in files {
                println!("{}:{}", hit.workspace, hit.path);
            }
            for hit in matches {
                println!("{}:{}:{}: {}", hit.workspace, hit.path, hit.line, hit.text);
            }
        }
        Response::Similar {
            conversations,
            files,
        } => {
            if !conversations.is_empty() || files.is_empty() {
                print_matches(&conversations);
            }
            for hit in files {
                println!("{}:{}:{}: {}", hit.workspace, hit.path, hit.line, hit.text);
            }
        }
        Response::SimilarState { state } => print_similar(&state),
        Response::Terminal { terminal } => println!("{terminal}"),
        Response::Terminals { terminals } => {
            for terminal in terminals {
                println!("{}\t{}", terminal.id, terminal.title);
            }
        }
        // Escapes and all: what a terminal printed is only meaningful to
        // something that renders a terminal, and rewriting it here would be
        // guessing at a screen this end does not have.
        Response::TerminalHistory { data, .. } => {
            print!("{}", ginka_core::terminal::plain_text(&data))
        }
        Response::Usage {
            by_day,
            by_agent,
            by_account,
            plans,
            rates_fetched_at: _,
            mut by_model,
            by_project,
            models,
        } => {
            if by_day.is_empty() && !by_model.is_empty() {
                // Only the models asked for can leave the days empty then.
                println!("{}", rust_i18n::t!("cli.usage.no_such_model"));
            } else {
                print_usage(&by_day, &by_agent, &by_account, &plans);
                print_usage_rows(&by_project);
            }
            if !models.is_empty() {
                by_model.retain(|row| models.contains(&row.label));
            }
            print_usage_rows(&by_model);
        }
        Response::ReviewComments { comments } => {
            if comments.is_empty() {
                println!("{}", rust_i18n::t!("cli.review.empty"));
            }
            for comment in comments {
                println!(
                    "{:<34} {}{}  {}",
                    comment.id,
                    comment.path,
                    comment
                        .line
                        .map(|line| format!(":{line}"))
                        .unwrap_or_default(),
                    comment.text
                );
            }
        }
        Response::Branches { branches } => {
            for branch in branches {
                println!(
                    "{} {:<40} {}",
                    if branch.current { "*" } else { " " },
                    branch.name,
                    match (&branch.checked_out_at, branch.current) {
                        (Some(path), false) => path.display().to_string(),
                        _ => String::new(),
                    }
                );
            }
        }
        Response::Skills { skills, truncated } => {
            if skills.is_empty() {
                println!("{}", rust_i18n::t!("cli.skills.empty"));
            }
            for skill in &skills {
                println!(
                    "{:<3} {:<28} {}",
                    if skill.enabled { "on" } else { "off" },
                    skill.name,
                    skill.description.as_deref().unwrap_or_default()
                );
                for install in &skill.installs {
                    println!(
                        "    {:<8} {:<10} {}{}",
                        match install.scope {
                            ginka_protocol::model::SkillScope::Project => "project",
                            ginka_protocol::model::SkillScope::User => "user",
                        },
                        install.root_label,
                        install.directory.display(),
                        if install.enabled { "" } else { " (off)" }
                    );
                }
            }
            if truncated {
                eprintln!("{}", rust_i18n::t!("cli.skills.truncated"));
            }
        }
        Response::Commands { commands } => {
            if commands.is_empty() {
                println!("{}", rust_i18n::t!("cli.commands.empty"));
            }
            for command in commands {
                println!(
                    "/{:<24} {:<8} {}",
                    command.name,
                    match command.scope {
                        ginka_protocol::CommandScope::BuiltIn => "built-in",
                        ginka_protocol::CommandScope::Project => "project",
                        ginka_protocol::CommandScope::User => "user",
                        ginka_protocol::CommandScope::Provider => "agent",
                    },
                    command.description
                );
            }
        }
        Response::Merged { outcome } => println!(
            "{}",
            if outcome.fast_forward {
                rust_i18n::t!(
                    "cli.merged.fast_forward",
                    into = &outcome.into,
                    commit = &outcome.commit[..outcome.commit.len().min(12)]
                )
            } else {
                rust_i18n::t!(
                    "cli.merged",
                    into = &outcome.into,
                    commit = &outcome.commit[..outcome.commit.len().min(12)]
                )
            }
        ),
        Response::Committed { commit } => println!(
            "{}",
            rust_i18n::t!("cli.committed", commit = &commit[..commit.len().min(12)])
        ),
        Response::Transcript { entries } => {
            if entries.is_empty() {
                println!("{}", rust_i18n::t!("cli.transcript.empty"));
            }
            for entry in entries {
                println!("{}", ginka_cli_format::transcript_line(&entry));
            }
        }
        Response::QueuedMessages {
            messages,
            paused,
            resume_at,
            ..
        } => {
            match resume_at.and_then(|at| chrono::DateTime::from_timestamp(at, 0)) {
                Some(at) => println!(
                    "{}",
                    rust_i18n::t!(
                        "cli.queue.resumes_at",
                        at = at
                            .with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M")
                            .to_string()
                    )
                ),
                None if paused && !messages.is_empty() => {
                    println!("{}", rust_i18n::t!("cli.queue.paused"))
                }
                None => {}
            }
            for (index, message) in messages.into_iter().enumerate() {
                println!(
                    "{}\t{}\t{}{}",
                    index,
                    message.id,
                    message.text.replace(['\r', '\n'], " "),
                    if message.sent {
                        format!("\t{}", rust_i18n::t!("cli.queue.sent"))
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
}

/// Allow every setup of a project that is not allowed yet, and ask for them
/// again.
async fn allow_setups(client: &Client, project: ProjectName) -> Result<Request> {
    let asked = Request::ProjectSetup {
        project: project.clone(),
    };
    let answer = client.request(asked.clone()).await;
    let Response::ProjectSetup { setups } = answer.map_err(|error| anyhow::anyhow!("{error}"))?
    else {
        anyhow::bail!("unexpected answer");
    };
    for setup in setups {
        if setup.problem.is_some() || (setup.allowed && setup.waiting.is_empty()) {
            continue;
        }
        client
            .request(Request::AllowSetup {
                project: project.clone(),
                folder: setup.folder,
                commands: setup.commands,
            })
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
    }
    Ok(asked)
}

fn print_setups(setups: &[ginka_protocol::model::FolderSetup]) {
    for setup in setups {
        println!("{}", setup.folder.display());
        if let Some(problem) = &setup.problem {
            println!("  {problem}");
            continue;
        }
        if setup.commands.is_empty() && setup.copy.is_empty() {
            println!("  {}", rust_i18n::t!("cli.setup.none"));
        }
        for path in &setup.copy {
            println!("  {}", rust_i18n::t!("cli.setup.copy", path = path));
        }
        for command in &setup.commands {
            println!("  $ {command}");
        }
        if !setup.allowed {
            println!("  {}", rust_i18n::t!("cli.setup.asks"));
        }
        for workspace in &setup.waiting {
            println!(
                "  {}",
                rust_i18n::t!("cli.setup.waiting", workspace = workspace.0)
            );
        }
    }
}

fn print_projects(projects: &[Project]) {
    if projects.is_empty() {
        println!("{}", rust_i18n::t!("cli.projects.empty"));
        return;
    }
    for project in projects {
        println!(
            "{:<24} {:<6} {}{}",
            project.name.0,
            project.kind.as_str(),
            project.path.display(),
            project
                .label
                .as_ref()
                .map(|label| format!("  [{label}]"))
                .unwrap_or_default()
        );
        for folder in &project.folders {
            println!("{:<31} + {}", "", folder.display());
        }
    }
}

fn print_workspaces(workspaces: &[WorkspaceSummary]) {
    if workspaces.is_empty() {
        println!("{}", rust_i18n::t!("cli.workspaces.empty"));
        return;
    }
    for summary in workspaces {
        println!(
            "{:<32} {:<24} {:<10} {}{}",
            summary.id().0,
            summary.worktree.branch,
            ginka_cli_format::status_label(&summary.status),
            summary.worktree.path.display(),
            summary
                .worktree
                .folder
                .as_ref()
                .map(|folder| format!("  [{folder}]"))
                .unwrap_or_default()
        );
        if let Some(on) = &summary.stacked_on {
            println!(
                "  {}",
                if on.merged {
                    rust_i18n::t!("stack.on.merged", branch = on.branch)
                } else if on.behind {
                    rust_i18n::t!("stack.on.behind", branch = on.branch)
                } else {
                    rust_i18n::t!("stack.on", branch = on.branch)
                }
            );
        }
        for repository in &summary.repositories {
            println!(
                "  {:<30} {:<24} {:<10} {}{}",
                format!("@{}", repository.name),
                repository.branch,
                ginka_cli_format::status_label(&repository.status),
                repository.path.display(),
                if repository.own {
                    String::new()
                } else {
                    format!("  ({})", rust_i18n::t!("cli.workspace.shared_folder"))
                }
            );
        }
        if let Some(until) = summary.worktree.snoozed_until {
            use chrono::TimeZone as _;
            let until = (until != ginka_protocol::model::SNOOZED_INDEFINITELY)
                .then(|| chrono::Local.timestamp_opt(until, 0).single())
                .flatten();
            match until {
                Some(at) => println!(
                    "  {}",
                    rust_i18n::t!(
                        "cli.workspace.snoozed_until",
                        until = at.format("%Y-%m-%d %H:%M").to_string()
                    )
                ),
                None => println!("  {}", rust_i18n::t!("cli.workspace.snoozed")),
            }
        }
    }
}

/// What each agent CLI says about itself.
///
/// The readiness column is the point: an agent that is missing or signed out
/// should be visible here rather than in a session that failed.
fn print_agents(agents: &[AgentStatus]) {
    for agent in agents {
        let state = if !agent.installed {
            rust_i18n::t!("cli.agent.missing").to_string()
        } else if agent.authenticated == Some(false) {
            rust_i18n::t!("cli.agent.signed_out").to_string()
        } else {
            rust_i18n::t!("cli.agent.ready").to_string()
        };
        println!(
            "{:<10} {:<14} {:<12} {:<14} {}",
            agent.id,
            agent.display_name,
            agent.version.clone().unwrap_or_default(),
            state,
            agent.detail.clone().unwrap_or_default()
        );
    }
}

fn print_registry_agents(agents: &[ginka_protocol::model::RegistryAgent]) {
    for agent in agents {
        let state = if let Some(driver) = &agent.covered_by {
            rust_i18n::t!("cli.registry.covered", agent = driver)
        } else if agent.update_available() {
            rust_i18n::t!(
                "cli.registry.update",
                version = agent.installed.clone().unwrap_or_default()
            )
        } else if agent.installed.is_some() {
            rust_i18n::t!("cli.registry.installed")
        } else if agent.source.is_none() {
            rust_i18n::t!("cli.registry.not_here")
        } else {
            "".into()
        };
        println!(
            "{:<22} {:<22} {:<14} {state}",
            agent.id, agent.name, agent.version
        );
    }
}

fn print_sessions(sessions: &[Session]) {
    if sessions.is_empty() {
        println!("{}", rust_i18n::t!("cli.sessions.empty"));
        return;
    }
    for session in sessions {
        println!(
            "{:<34} {:<24} {:<10} {:<8} {}",
            session.id.0,
            session.workspace.0,
            session.agent,
            session.state.as_str(),
            // The title says what the conversation is about; the summary says
            // what it is doing. A list is read for the first.
            session
                .title
                .clone()
                .or_else(|| session.summary.clone())
                .unwrap_or_default()
        );
    }
}

/// What changed, as a summary or as the diff itself.
fn print_changes(changes: &Changes, patch: bool) {
    if changes.is_empty() {
        println!("{}", rust_i18n::t!("cli.changes.empty"));
        return;
    }
    for file in &changes.files {
        println!(
            "{:<4} +{:<5} -{:<5} {}",
            match file.kind {
                ginka_protocol::ChangeKind::Added => "add",
                ginka_protocol::ChangeKind::Modified => "mod",
                ginka_protocol::ChangeKind::Deleted => "del",
                ginka_protocol::ChangeKind::Renamed => "ren",
            },
            file.added,
            file.removed,
            file.label()
        );
        if !patch {
            continue;
        }
        for hunk in &file.hunks {
            println!("  {}", hunk.header);
            for line in &hunk.lines {
                let marker = match line.kind {
                    ginka_protocol::LineKind::Added => '+',
                    ginka_protocol::LineKind::Removed => '-',
                    ginka_protocol::LineKind::Context => ' ',
                };
                println!("  {marker}{}", line.text);
            }
        }
    }
    let (added, removed) = changes.totals();
    println!(
        "{}",
        rust_i18n::t!(
            "cli.changes.total",
            files = changes.files.len(),
            added = added,
            removed = removed
        )
    );
}

/// Where a search found what it was looking for.
fn print_matches(matches: &[SessionMatch]) {
    if matches.is_empty() {
        println!("{}", rust_i18n::t!("cli.search.empty"));
        return;
    }
    for found in matches {
        println!(
            "{:<34} {:<5} {:<24} {}",
            found.session.0,
            found.seq,
            found.title.clone().unwrap_or_default(),
            found.excerpt
        );
    }
}

/// What similarity search is doing, and how much it has read.
fn print_similar(state: &ginka_protocol::model::SimilarState) {
    use ginka_protocol::model::SimilarPhase;
    let phase = serde_json::to_value(state.phase).unwrap_or_default();
    let mut phase = phase.as_str().unwrap_or_default().to_string();
    if state.total > 0 {
        phase = format!("{phase} ({}/{})", state.done, state.total);
    }
    println!("{}", rust_i18n::t!("cli.similar.state", phase = phase));
    if state.phase == SimilarPhase::Ready {
        println!(
            "{}",
            rust_i18n::t!(
                "cli.similar.known",
                conversations = state.conversations,
                files = state.files
            )
        );
    }
    if let Some(error) = &state.error {
        println!("{error}");
    }
}

/// Conversations the CLIs started, one per line: what `adopt` takes first.
fn print_cli_sessions(sessions: &[ginka_protocol::model::CliSession]) {
    if sessions.is_empty() {
        println!("{}", rust_i18n::t!("cli.session.cli.empty"));
        return;
    }
    for session in sessions {
        println!(
            "{:<7} {:<38} {:>4}  {}",
            session.agent, session.vendor_session_id, session.prompts, session.title
        );
    }
}

/// Where the CLIs have been run, one per line: what `import` takes.
fn print_cli_directories(directories: &[ginka_protocol::model::CliDirectory]) {
    if directories.is_empty() {
        println!("{}", rust_i18n::t!("cli.import.empty"));
        return;
    }
    for directory in directories {
        println!(
            "{:>4}  {:<5} {:<14} {:<16} {}",
            directory.sessions,
            age_label(now() - directory.updated_at),
            directory.agents.join(","),
            directory
                .project
                .as_ref()
                .map_or("-", |project| project.0.as_str()),
            directory.path.display()
        );
    }
}

/// What an import brought in, in one line.
fn print_imported(count: usize, failed: u32) {
    println!("{}", rust_i18n::t!("cli.import.done", count = count));
    if failed > 0 {
        println!("{}", rust_i18n::t!("cli.import.failed", count = failed));
    }
}

/// Import what the CLIs keep for one directory, registering it first when it
/// is not part of a project.
fn import(daemon: &Discovery, path: &Path, days: u32, json: bool) -> Result<()> {
    let path = std::fs::canonicalize(path)
        .with_context(|| format!("no directory at {}", path.display()))?;
    smol::block_on(async {
        let client = connect(daemon).await?;
        let (count, failed) = import_directory(&client, &path, days).await?;
        report_import(count, failed, json);
        Ok(())
    })
}

/// Import every directory the CLIs have been run in.
fn import_all(daemon: &Discovery, days: u32, json: bool) -> Result<()> {
    smol::block_on(async {
        let client = connect(daemon).await?;
        let directories = match client.request(Request::CliDirectories).await {
            Ok(Response::CliDirectories { directories }) => directories,
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        };
        let since = match days {
            0 => i64::MIN,
            days => now() - i64::from(days) * 24 * 60 * 60,
        };
        let (mut count, mut failed) = (0, 0);
        for directory in directories
            .iter()
            .filter(|directory| directory.updated_at >= since)
        {
            // One directory that cannot be a project does not stop the rest.
            match import_directory(&client, &directory.path, days).await {
                Ok((more, unread)) => {
                    count += more;
                    failed += unread;
                }
                Err(error) => eprintln!("{}: {error:#}", directory.path.display()),
            }
        }
        report_import(count, failed, json);
        Ok(())
    })
}

fn report_import(count: usize, failed: u32, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::json!({"imported": count, "failed": failed})
        );
    } else {
        print_imported(count, failed);
    }
}

async fn import_directory(client: &Client, path: &Path, days: u32) -> Result<(usize, u32)> {
    let ask = async |request| {
        client
            .request(request)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
    };
    let workspaces = match ask(Request::ListWorkspaces { project: None }).await? {
        Response::Workspaces { workspaces } => workspaces,
        other => anyhow::bail!("unexpected answer {other:?}"),
    };
    let project_at = |path: &Path| {
        workspaces
            .iter()
            .find(|workspace| workspace.worktree.path == path)
            .map(|workspace| workspace.worktree.project.clone())
    };
    // A directory of a repository is brought in with the repository.
    let root = ginka_core::cli_sessions::repository_of(path);
    let (held, path) = match (project_at(path), root) {
        (None, Some(root)) => (project_at(&root), root),
        (held, _) => (held, path.to_path_buf()),
    };
    let project = match held {
        Some(project) => project,
        None => match ask(Request::AddProject { path, label: None }).await? {
            Response::Project { project } => project.name,
            other => anyhow::bail!("unexpected answer {other:?}"),
        },
    };
    match ask(Request::ImportCliSessions {
        project,
        days: Some(days),
    })
    .await?
    {
        Response::CliImported { sessions, failed } => Ok((sessions.len(), failed)),
        other => anyhow::bail!("unexpected answer {other:?}"),
    }
}

/// Run the vendor's own CLI on a session's thread, in this terminal, and read
/// back what was said once it exits.
fn resume_here(daemon: &Discovery, session: &str) -> Result<()> {
    let id = SessionId(session.to_string());
    let command = smol::block_on(async {
        let client = connect(daemon).await?;
        match client
            .request(Request::ResumeCommand {
                session: id.clone(),
            })
            .await
        {
            Ok(Response::ResumeCommand { command }) => Ok(command),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    let status = std::process::Command::new(&command.program)
        .args(&command.args)
        .current_dir(&command.cwd)
        .envs(command.env.iter().map(|(name, value)| (name, value)))
        .status()
        .with_context(|| format!("running {}", command.program))?;
    let added = smol::block_on(async {
        let client = connect(daemon).await?;
        match client
            .request(Request::SyncCliSession { session: id })
            .await
        {
            Ok(Response::CliSynced { added }) => Ok(added),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    println!("{}", rust_i18n::t!("cli.session.synced", count = added));
    anyhow::ensure!(status.success(), "{} exited with {status}", command.program);
    Ok(())
}

/// What the work cost, by day and by agent.
fn print_usage(
    by_day: &[UsageRow],
    by_agent: &[UsageRow],
    by_account: &[UsageRow],
    plans: &[PlanSnapshot],
) {
    if by_day.is_empty() {
        println!("{}", rust_i18n::t!("cli.usage.empty"));
        print_plans(plans);
        return;
    }
    let row = |row: &UsageRow| {
        println!(
            "{:<14} {:>10} in {:>8} out {:>8} cached  {:>4} turns  {}",
            row.label,
            row.totals.input_tokens,
            row.totals.output_tokens,
            row.totals.cache_read_tokens,
            row.totals.turns,
            // A vendor that does not price its work says nothing rather than
            // zero, which would be a claim that it was free.
            match (row.totals.cost_usd, row.totals.unpriced) {
                // `≈` for a figure priced from the public table rather than
                // by the vendor (§3.3 N13).
                (Some(cost), 0) if row.totals.estimated => format!("≈${cost:.2}"),
                (Some(cost), 0) => format!("${cost:.2}"),
                (Some(cost), unpriced) => format!(
                    "{}${cost:.2} + {unpriced} unpriced",
                    if row.totals.estimated { "≈" } else { "" }
                ),
                (None, unpriced) if unpriced > 0 => format!("{unpriced} unpriced"),
                (None, _) => String::new(),
            }
        )
    };
    for entry in by_day {
        row(entry);
    }
    println!();
    for entry in by_agent {
        row(entry);
    }
    println!();
    for entry in by_account {
        row(entry);
    }
    if !plans.is_empty() {
        println!();
        print_plans(plans);
    }
}

/// A further section of `ginka usage`: a blank line, then a row per label.
fn print_usage_rows(rows: &[UsageRow]) {
    if rows.is_empty() {
        return;
    }
    println!();
    for row in rows {
        println!(
            "{:<24} {:>10} in {:>8} out {:>8} cached  {}",
            row.label,
            row.totals.input_tokens,
            row.totals.output_tokens,
            row.totals.cache_read_tokens,
            match (row.totals.cost_usd, row.totals.estimated) {
                (Some(cost), true) => format!("≈${cost:.2}"),
                (Some(cost), false) => format!("${cost:.2}"),
                (None, _) => String::new(),
            }
        );
    }
}

/// One line per login: id, provider, label, signed in, and either the
/// tightest of its windows or where it lives.
fn print_accounts(accounts: &[Account], plans: &[PlanSnapshot]) {
    let now = now();
    for account in accounts {
        let state = match account.signed_in {
            Some(true) => rust_i18n::t!("cli.agent.ready").to_string(),
            Some(false) => rust_i18n::t!("cli.agent.signed_out").to_string(),
            None => String::new(),
        };
        let plan = plans
            .iter()
            .find(|snapshot| snapshot.account == account.id)
            .map(|snapshot| plan_line(snapshot, now))
            .unwrap_or_default();
        println!(
            "{:<18} {:<8} {:<16} {:<12} {}",
            if account.active {
                format!("* {}", account.id.0)
            } else {
                account.id.0.clone()
            },
            account.provider.as_str(),
            account.label,
            state,
            if plan.is_empty() {
                account
                    .home
                    .as_ref()
                    .map(|home| home.display().to_string())
                    .unwrap_or_default()
            } else {
                plan
            }
        );
    }
}

/// One connector per block: its state, then one line per bound channel.
fn print_connectors(connectors: &[ConnectorState]) {
    for connector in connectors {
        let state = if !connector.enabled {
            rust_i18n::t!("cli.connector.disabled").to_string()
        } else if connector.connected {
            rust_i18n::t!(
                "cli.connector.connected",
                age = age_label(now() - connector.since.unwrap_or_else(now))
            )
            .to_string()
        } else {
            rust_i18n::t!("cli.connector.disconnected").to_string()
        };
        println!("{:<8} {state}", connector.id);
        if let Some(error) = &connector.last_error {
            println!(
                "         {}",
                rust_i18n::t!("cli.connector.error", error = error)
            );
        }
        if connector.bindings.is_empty() {
            println!("         {}", rust_i18n::t!("cli.connector.bindings.empty"));
        }
        for binding in &connector.bindings {
            println!(
                "         {:<14} {:<24} {:<8} {:<8} {}",
                binding.channel, binding.target, binding.agent, binding.trigger, binding.worktree
            );
        }
    }
}

/// Every window of every reading, with how old the reading is.
fn print_plans(plans: &[PlanSnapshot]) {
    let now = now();
    for snapshot in plans {
        println!("{:<18} {}", snapshot.account.0, plan_line(snapshot, now));
    }
}

/// `pro · 5h 92% resets in 40m · week 40% resets in 3d 2h · 5m ago`
fn plan_line(snapshot: &PlanSnapshot, now: i64) -> String {
    let mut parts: Vec<String> = snapshot.usage.plan.iter().cloned().collect();
    for window in &snapshot.usage.windows {
        let reset = window.reset_label(now);
        parts.push(if reset.is_empty() {
            format!("{} {:.0}%", window.label, window.used_percent)
        } else {
            format!("{} {:.0}% {reset}", window.label, window.used_percent)
        });
    }
    if let Some(count) = snapshot.usage.reset_credits.filter(|count| *count > 0) {
        parts.push(rust_i18n::t!("account.reset.held", count = count).to_string());
    }
    parts.push(
        rust_i18n::t!("cli.plan.age", age = age_label(now - snapshot.observed_at)).to_string(),
    );
    parts.join(" · ")
}

/// How long ago, in the coarsest unit that is not zero.
fn age_label(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// `90s`, `30m`, `3h`, `2d` or `1w` in seconds.
fn seconds_in(time: &str) -> Result<i64> {
    let time = time.trim();
    let number = time.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match &time[number.len()..] {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 604_800,
        _ => anyhow::bail!("expected a time such as 30m, 3h or 2d, not {time:?}"),
    };
    number
        .parse::<i64>()
        .ok()
        .filter(|count| *count > 0)
        .and_then(|count| count.checked_mul(unit))
        .with_context(|| format!("expected a time such as 30m, 3h or 2d, not {time:?}"))
}

/// Unix seconds, for the ages the account list shows.
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// What the ACP registry has, narrowed to `query`.
fn registry_agents(daemon: &Discovery, query: Option<&str>, json: bool) -> Result<()> {
    let (mut agents, error) = smol::block_on(async {
        let client = connect(daemon).await?;
        match client.request(Request::ListRegistryAgents).await {
            Ok(Response::RegistryAgents { agents, error }) => Ok((agents, error)),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    if let Some(query) = query {
        agents.retain(|agent| agent.matches(query));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&agents)?);
    } else {
        print_registry_agents(&agents);
    }
    match error {
        Some(error) => anyhow::bail!("{error}"),
        None => Ok(()),
    }
}

/// How long an agent is given to say how it is signed in to, and how long its
/// user is given to do it in a browser.
const SIGN_IN_ANSWER: std::time::Duration = std::time::Duration::from_secs(60);
const SIGN_IN: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Sign in to an agent installed from the ACP registry, in this terminal: the
/// agent is asked which ways it has, and goes through the one chosen itself.
fn registry_agent_login(paths: &ginka_core::Paths, id: &str, method: Option<&str>) -> Result<()> {
    use ginka_core::acp_registry::{Connection, SignInStep, sign_ins};
    use std::io::{IsTerminal as _, Write as _};
    let daemon: settings::DaemonSettings = settings::load(&paths.daemon_settings());
    let agent = daemon.acp_agents.get(id).ok_or_else(|| {
        anyhow::anyhow!(
            "{id} is not installed from the ACP registry; `ginka agents registry` lists what is"
        )
    })?;
    let command = agent.command();
    // Somewhere without a project in it, whose settings are not this login's.
    let place = paths.acp_agents();
    let mut connection = Connection::open(&command, &place)?;
    let hello = connection.initialize(SIGN_IN_ANSWER)?;
    let mut ways = sign_ins(&hello, &command);
    if ways.is_empty() {
        anyhow::bail!("{} names no way to sign in", agent.name);
    }
    let chosen = match method {
        Some(method) => ways.iter().position(|way| way.id == method),
        None if ways.len() == 1 => Some(0),
        None => {
            for (number, way) in ways.iter().enumerate() {
                let about = way.description.as_deref().unwrap_or_default();
                println!("{}. {} ({})  {about}", number + 1, way.name, way.id);
            }
            if !std::io::stdin().is_terminal() {
                anyhow::bail!("name one of these with --method");
            }
            print!("{} ", rust_i18n::t!("cli.registry.login.which"));
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            let number = answer.trim().parse::<usize>().ok();
            number.and_then(|number| number.checked_sub(1))
        }
    };
    let Some(way) = chosen
        .filter(|at| *at < ways.len())
        .map(|at| ways.remove(at))
    else {
        anyhow::bail!("{} has no such way to sign in", agent.name);
    };
    match way.how {
        SignInStep::Agent => {
            println!(
                "{}",
                rust_i18n::t!("cli.registry.login.wait", way = way.name)
            );
            connection.request(
                "authenticate",
                serde_json::json!({"methodId": way.id}),
                SIGN_IN,
            )?;
        }
        SignInStep::Terminal(command) => {
            drop(connection);
            let status = std::process::Command::new(&command.program)
                .args(&command.args)
                .envs(command.env.iter().map(|(key, value)| (key, value)))
                .current_dir(&place)
                .status()
                .with_context(|| format!("running {}", command.program))?;
            if !status.success() {
                anyhow::bail!("{} exited with {status}", command.program);
            }
        }
        SignInStep::Variables(names) => anyhow::bail!(
            "{} is signed in to with {}; set it under `env` of `{id}` in {}",
            agent.name,
            names.join(", "),
            paths.daemon_settings().display()
        ),
    }
    println!(
        "{}",
        rust_i18n::t!("cli.registry.login.done", agent = agent.name)
    );
    Ok(())
}

/// Run the vendor's own sign-in for a login, in this terminal.
///
/// The daemon says what to run and which directory to point it at; the
/// browser round-trip and the token are the vendor's, and this terminal is
/// where the user already is. Afterwards the daemon is asked again whether
/// the login worked, which is how the answer reaches every window too.
fn account_login(daemon: &Discovery, id: &str) -> Result<()> {
    let accounts = smol::block_on(async {
        let client = connect(daemon).await?;
        match client.request(Request::Accounts).await {
            Ok(Response::Accounts { accounts }) => Ok(accounts),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    let account = accounts
        .iter()
        .find(|account| account.id.0 == id)
        .ok_or_else(|| anyhow::anyhow!("no account named {id}; `ginka account list` names them"))?;
    if account.login.is_none() && account.takes_api_key {
        anyhow::bail!("{id} signs in with an API key: `ginka account api-key {id}`");
    }
    let login = account.login.as_ref().ok_or_else(|| {
        anyhow::anyhow!(
            "{} has no sign-in command; sign in with the CLI itself",
            account.provider
        )
    })?;
    let status = std::process::Command::new(&login.program)
        .args(&login.args)
        .envs(login.env.iter().map(|(key, value)| (key, value)))
        .status()
        .with_context(|| format!("running {}", login.program))?;
    if !status.success() {
        anyhow::bail!("{} exited with {status}", login.program);
    }
    let signed_in = smol::block_on(async {
        let client = connect(daemon).await?;
        match client.request(Request::Accounts).await {
            Ok(Response::Accounts { accounts }) => Ok(accounts
                .into_iter()
                .find(|account| account.id.0 == id)
                .and_then(|account| account.signed_in)),
            Ok(other) => anyhow::bail!("unexpected answer {other:?}"),
            Err(error) => anyhow::bail!("{error}"),
        }
    })?;
    println!(
        "{}",
        match signed_in {
            Some(true) => rust_i18n::t!("cli.account.login.done"),
            Some(false) => rust_i18n::t!("cli.account.login.still_out"),
            None => rust_i18n::t!("cli.account.login.unknown"),
        }
    );
    Ok(())
}

/// A key, typed without being shown or read from standard input. Never an
/// argument: every user of the machine can read those.
fn ask_key(prompt: &str) -> Result<String> {
    use std::io::IsTerminal as _;
    if std::io::stdin().is_terminal() {
        Ok(rpassword::prompt_password(prompt)?)
    } else {
        body_or_stdin(None)
    }
}

/// Ask for an API key and have the daemon pass it to the login's CLI.
fn account_api_key(daemon: &Discovery, id: String, replace: bool) -> Result<()> {
    let key = ask_key(&rust_i18n::t!("cli.account.key.ask", login = id))?;
    let request = Request::SetAccountKey {
        id: AccountId(id.clone()),
        key: ApiKey::new(key),
        replace,
    };
    smol::block_on(async {
        let client = connect(daemon).await?;
        client
            .request(request)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
    })?;
    println!("{}", rust_i18n::t!("cli.account.key.done", login = id));
    Ok(())
}

fn print_checkpoints(checkpoints: &[Checkpoint]) {
    if checkpoints.is_empty() {
        println!("{}", rust_i18n::t!("cli.checkpoints.empty"));
        return;
    }
    for checkpoint in checkpoints {
        println!(
            "{:<34} turn {:<4} {:<12} {}",
            checkpoint.id.0,
            checkpoint.turn,
            &checkpoint.commit[..checkpoint.commit.len().min(12)],
            checkpoint.label
        );
    }
}

/// Formatting shared by the printers, kept apart so it can be tested.
mod ginka_cli_format {
    use ginka_protocol::AgentEvent;
    use ginka_protocol::model::{BranchStatus, TranscriptEntry, TranscriptPayload};

    /// A one-word summary of a worktree's git status.
    pub fn status_label(status: &BranchStatus) -> String {
        if status.conflict {
            return "conflict".to_string();
        }
        let mut parts = Vec::new();
        if status.dirty {
            parts.push("dirty".to_string());
        }
        if status.ahead > 0 {
            parts.push(format!("+{}", status.ahead));
        }
        if status.behind > 0 {
            parts.push(format!("-{}", status.behind));
        }
        if parts.is_empty() {
            return "clean".to_string();
        }
        parts.join(" ")
    }

    /// One transcript entry as a line of output.
    /// Answers from `--answer "Question=choice"` pairs; a question named more
    /// than once gets every choice, in the order given.
    pub fn answers(pairs: &[String]) -> anyhow::Result<ginka_protocol::question::Answers> {
        let mut answers = ginka_protocol::question::Answers::default();
        for pair in pairs {
            let (question, choice) = pair.split_once('=').ok_or_else(|| {
                anyhow::anyhow!("--answer takes \"question=choice\", not {pair:?}")
            })?;
            answers
                .answers
                .entry(question.trim().to_string())
                .or_default()
                .push(choice.trim().to_string());
        }
        Ok(answers)
    }

    pub fn transcript_line(entry: &TranscriptEntry) -> String {
        match &entry.payload {
            TranscriptPayload::User { text } => format!("{:>4}  you  {text}", entry.seq),
            TranscriptPayload::Response { request_id, text } => {
                format!("{:>4}  you  [{request_id}] {text}", entry.seq)
            }
            TranscriptPayload::Agent { event } => {
                format!("{:>4}  {}", entry.seq, describe(event))
            }
        }
    }

    fn describe(event: &AgentEvent) -> String {
        match event {
            AgentEvent::TextDelta { text } => text.clone(),
            AgentEvent::Reasoning { text } => format!("(thinking) {text}"),
            AgentEvent::ToolCall { activity } => {
                format!("[{}] {}", activity.kind_str(), activity.title)
            }
            AgentEvent::ToolResult { activity } => {
                let marker = if activity.failed { "!" } else { " " };
                let first = activity
                    .detail
                    .as_deref()
                    .and_then(|detail| detail.lines().next())
                    .unwrap_or("");
                format!("[result]{marker} {first}")
            }
            AgentEvent::SubagentStarted { title, .. } => {
                format!("[subagent] {title}")
            }
            AgentEvent::SubagentStep { step, .. } => {
                let marker = match step.status {
                    Some(ginka_protocol::SubagentStepStatus::Running) => "…",
                    Some(ginka_protocol::SubagentStepStatus::Completed) => "✓",
                    Some(ginka_protocol::SubagentStepStatus::Failed) => "!",
                    None => "·",
                };
                format!("[subagent {marker}] {}", step.text)
            }
            AgentEvent::SubagentFinished {
                summary, failed, ..
            } => {
                let marker = if *failed { "!" } else { "✓" };
                format!(
                    "[subagent {marker}] {}",
                    summary.as_deref().unwrap_or_default()
                )
            }
            // The id in brackets is what `session respond` answers.
            AgentEvent::AskUser { id, questions, .. } if !questions.is_empty() => {
                let mut lines = vec![format!("? [{id}]")];
                for question in questions {
                    let header = question
                        .header
                        .as_deref()
                        .map(|header| format!("{header}: "))
                        .unwrap_or_default();
                    let several = if question.multi_select {
                        " (pick any)"
                    } else {
                        ""
                    };
                    lines.push(format!("  {header}{}{several}", question.question));
                    for (number, choice) in question.options.iter().enumerate() {
                        lines.push(match &choice.description {
                            Some(description) => {
                                format!("    {}. {} — {description}", number + 1, choice.label)
                            }
                            None => format!("    {}. {}", number + 1, choice.label),
                        });
                    }
                }
                lines.join("\n")
            }
            AgentEvent::AskUser {
                id,
                question,
                options,
                ..
            } => {
                if options.is_empty() {
                    format!("? {question} [{id}]")
                } else {
                    format!("? {question} [{id}] {}", options.join(" / "))
                }
            }
            AgentEvent::PlanProposal { id, plan } => format!("plan [{id}]: {plan}"),
            AgentEvent::Usage { usage } => format!(
                "usage: {} in, {} out",
                usage.input_tokens, usage.output_tokens
            ),
            AgentEvent::ContextUsage { usage } => format!(
                "context: {}/{} ({:.0}%)",
                usage.used_tokens,
                usage.window_tokens,
                usage.used_percent()
            ),
            AgentEvent::PlanUsage { usage } => match usage.tightest() {
                Some(window) => format!("plan: {} {:.0}% used", window.label, window.used_percent),
                None => String::new(),
            },
            AgentEvent::TurnEnd { turn } => format!("-- end of turn {turn} --"),
            AgentEvent::SessionResult { state, summary } => format!(
                "== {} {}",
                state.as_str(),
                summary.clone().unwrap_or_default()
            ),
            AgentEvent::Connected { model, .. } => match model {
                Some(model) => format!("-- connected ({model}) --"),
                None => "-- connected --".to_string(),
            },
            AgentEvent::AgentTitle { title } => format!("-- titled: {title} --"),
            AgentEvent::Permission { id, request } => format!("? permission [{id}]: {request}"),
            AgentEvent::SteerRejected { reason } => format!(
                "-- steer refused{} --",
                reason
                    .as_deref()
                    .map(|reason| format!(": {reason}"))
                    .unwrap_or_default()
            ),
            AgentEvent::ProcessExited { code } => match code {
                Some(code) => format!("-- agent exited ({code}) --"),
                None => "-- agent exited --".to_string(),
            },
            // Said out loud rather than dropped: a shape this build does not
            // know is how a vendor's format change first shows up.
            AgentEvent::PreApproved { request } => {
                format!("-- always allowed here: {} --", request.replace('\n', " "))
            }
            AgentEvent::Unsupported { shape } => format!("-- not understood: {shape} --"),
            // Nothing a transcript reader needs to see.
            AgentEvent::Commands { .. }
            | AgentEvent::TurnStarted { .. }
            | AgentEvent::SteerAccepted => String::new(),
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn answer_pairs_become_answers_per_question() {
            let answers = super::answers(&[
                "Which database?=SQLite".into(),
                "Which features? = Auth".into(),
                "Which features?=Billing".into(),
            ])
            .unwrap();
            assert_eq!(answers.line("Which database?").as_deref(), Some("SQLite"));
            assert_eq!(
                answers.line("Which features?").as_deref(),
                Some("Auth, Billing")
            );
            assert!(super::answers(&["no equals sign".into()]).is_err());
        }

        use super::*;
        use crate::{ChangeSource, Cli, Request, request_for};
        use clap::Parser;

        #[test]
        fn checkpoint_undo_uses_the_guarded_daemon_request() {
            let cli = Cli::try_parse_from(["ginka", "checkpoint", "undo", "c-1"]).unwrap();
            assert!(matches!(request_for(cli.command).unwrap(),
                Request::UndoTurn { checkpoint } if checkpoint.0 == "c-1"));
        }

        #[test]
        fn changes_turn_selects_one_completed_checkpoint() {
            let cli = Cli::try_parse_from(["ginka", "changes", "w", "--turn", "c-1"]).unwrap();
            let request = request_for(cli.command).unwrap();
            assert!(matches!(
                request,
                Request::WorkspaceChanges {
                    source: ChangeSource::Turn { checkpoint },
                    ..
                } if checkpoint.0 == "c-1"
            ));
            assert!(
                Cli::try_parse_from(["ginka", "changes", "w", "--turn", "c-1", "--staged"])
                    .is_err()
            );
        }

        #[test]
        fn changes_context_is_bounded_and_sent_to_the_daemon() {
            let cli = Cli::try_parse_from(["ginka", "changes", "w", "--context", "10"]).unwrap();
            assert!(matches!(
                request_for(cli.command).unwrap(),
                Request::WorkspaceChanges {
                    context_lines: Some(10),
                    ..
                }
            ));
            assert!(Cli::try_parse_from(["ginka", "changes", "w", "--context", "26"]).is_err());
        }

        #[test]
        fn a_clean_worktree_says_so_rather_than_showing_nothing() {
            assert_eq!(status_label(&BranchStatus::default()), "clean");
        }

        #[test]
        fn a_conflict_outranks_everything_else_worth_saying() {
            let status = BranchStatus {
                conflict: true,
                dirty: true,
                ahead: 2,
                ..BranchStatus::default()
            };
            assert_eq!(status_label(&status), "conflict");
        }

        #[test]
        fn divergence_is_shown_next_to_dirtiness() {
            let status = BranchStatus {
                dirty: true,
                ahead: 2,
                behind: 1,
                ..BranchStatus::default()
            };
            assert_eq!(status_label(&status), "dirty +2 -1");
        }

        #[test]
        fn a_question_names_the_request_id_an_answer_is_sent_to() {
            let entry = |event| TranscriptEntry {
                seq: 9,
                at: 0,
                payload: TranscriptPayload::Agent { event },
            };
            let asked = transcript_line(&entry(AgentEvent::AskUser {
                id: "q-7".into(),
                question: "Which parser?".into(),
                options: vec!["serde".into(), "hand-written".into()],
                questions: Vec::new(),
            }));
            assert!(asked.contains("Which parser?"), "{asked}");
            assert!(asked.contains("[q-7]"), "{asked}");
            assert!(asked.contains("serde / hand-written"), "{asked}");
            let form = transcript_line(&entry(AgentEvent::AskUser {
                id: "q-8".into(),
                question: "Which database?".into(),
                options: Vec::new(),
                questions: vec![ginka_protocol::question::Question {
                    header: Some("DB".into()),
                    question: "Which database?".into(),
                    options: vec![ginka_protocol::question::Choice {
                        label: "SQLite".into(),
                        description: Some("a local file".into()),
                    }],
                    multi_select: true,
                }],
            }));
            assert!(form.contains("[q-8]"), "{form}");
            assert!(form.contains("DB: Which database? (pick any)"), "{form}");
            assert!(form.contains("1. SQLite — a local file"), "{form}");
            let permission = transcript_line(&entry(AgentEvent::Permission {
                id: "p-1".into(),
                request: "run cargo test".into(),
            }));
            assert!(permission.contains("[p-1]"), "{permission}");
            let plan = transcript_line(&entry(AgentEvent::PlanProposal {
                id: "plan-2".into(),
                plan: "do it".into(),
            }));
            assert!(plan.contains("[plan-2]"), "{plan}");
        }

        #[test]
        fn a_transcript_line_says_who_spoke() {
            let entry = TranscriptEntry {
                seq: 7,
                at: 0,
                payload: TranscriptPayload::User {
                    text: "write the test first".into(),
                },
            };
            assert!(transcript_line(&entry).contains("you  write the test first"));
        }

        #[test]
        fn a_failing_tool_result_is_marked_in_the_log() {
            let entry = TranscriptEntry {
                seq: 1,
                at: 0,
                payload: TranscriptPayload::Agent {
                    event: AgentEvent::ToolResult {
                        activity: {
                            let mut activity = ginka_protocol::event::ActivityItem::from_tool(
                                Some("t".into()),
                                "Read",
                                &serde_json::json!({}),
                            );
                            activity.complete_with("no such file\nmore", true);
                            activity
                        },
                    },
                },
            };
            let line = transcript_line(&entry);
            assert!(line.contains("[result]!"), "{line}");
            assert!(!line.contains("more"), "only the first line: {line}");
        }
    }
}

/// One scheduled job on a line: id first, so a script can take it.
fn print_cron_job(job: &ginka_protocol::model::CronJob) {
    let next = match job.next_run_at {
        Some(at) => format_time(at),
        None => rust_i18n::t!("cli.cron.off").to_string(),
    };
    let last = job
        .last_run
        .as_ref()
        .map(|run| run.outcome.as_str())
        .unwrap_or("-");
    // What decides whether it fires, and where a reminder goes, are part of
    // the job: without them a listing reads as a different job.
    let mut extra = String::new();
    if let Some(precheck) = &job.precheck {
        extra.push_str(&format!("  if `{precheck}`"));
    }
    if let Some(session) = &job.session {
        extra.push_str(&format!("  → {}", session.0));
    }
    println!(
        "{}  {:<16} {:<8} {:<12} {:<20} next {}  last {}  {}{}",
        job.id,
        job.schedule,
        job.via.as_str(),
        job.project.0,
        job.name,
        next,
        last,
        job.body.replace(['\r', '\n'], " "),
        extra
    );
}

/// A Unix time as local wall-clock time.
fn format_time(at: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(at, 0)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| at.to_string())
}
