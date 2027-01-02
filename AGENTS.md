# AGENTS.md

Guidance for AI coding agents (and humans) working in this repository.

## What this project is

**Ginka is an IDE-agnostic coding-agent orchestrator built in Rust on GPUI.**

It is a native reimplementation of what [band-app/band](https://github.com/band-app/band) does — manage many coding agents across many projects and git worktrees, with chat, terminal, diff review and status in one window — replacing Band's Electron + local Node server with a single Rust binary plus a background daemon.

[Orca](https://www.onorca.dev/) informs the interaction design: prompt fan-out across worktrees, diff-line comments batched back to the agent, click-an-element design mode.

**Ginka is written here.** Other clients in this space are worth reading for behaviour and for the edge cases they have already hit, and worth looking at for how they render. No code from any of them is copied, ported or paraphrased into this repository — see the roadmap's R9 and its decision log.

**Read [`docs/roadmap.md`](docs/roadmap.md) before starting any non-trivial work.** It holds the architecture, the crate layout, the data model, the milestone plan and the open decisions. This file is the short version; the roadmap is authoritative.

**For anything that renders, read [`docs/ui.md`](docs/ui.md) too.** It holds the layout spec, the design tokens, the region-by-region breakdown, and the mapping from each region to the component that draws it.

**For anything that talks to a chat platform, read [`docs/connectors.md`](docs/connectors.md).** It is the design for the Slack connector — where it lives, what a message becomes, what the thread sees, and the security rules — and it is not implemented yet.

**For anything touching logins, `CLAUDE_CONFIG_DIR` / `CODEX_HOME`, or rate-limit headroom, read [`docs/accounts.md`](docs/accounts.md).** It is the design for several accounts per provider (N17), what each vendor can report about its windows, and why switching between accounts is manual.

## Current state

**M0 and M1 are largely landed, and M2's process split is in.** See `docs/roadmap.md` §5 for what each milestone still owes. What works today:

- A **daemon** owns the state: SQLite, git and agent processes. It binds loopback, publishes its port and a bearer token to `~/.ginka/daemon.json`, and pushes every mutation to connected clients with a sequence number and a bounded replay window.
- The **CLI and the app are both clients of it.** `ginka` registers projects, creates and removes worktrees, starts agents, reads transcripts, lists and restores checkpoints — and starts the daemon when there is none.
- **Agents run.** `claude` and `codex` drivers normalize their output into one `AgentEvent` stream; a turn is one process, follow-ups resume the vendor's session, and cancelling signals the process group. Transcripts are persisted as events.
- **Claude delegated agents are visible.** One parent row owns a bounded trail of the child's reasoning, messages and tool lifecycle, and is settled if the turn ends before a final report. Codex child-thread reporting waits on its app-server transport rather than guessing at `exec --json` output.
- **Checkpoints**: the worktree is snapshotted before the first turn and at every turn boundary, as a commit on no branch, and can be restored. A completed turn's **Undo** restores its starting files and partial staging without moving HEAD. It refuses later file/index changes, changed HEAD/branch and active agents in overlapping workspace roots, and retains a recovery checkpoint. UI, `ginka checkpoint undo` and MCP `ginka_undo_turn` share the same guarded daemon request.
- The shell renders one sidebar of projects and their sessions, a conversation and resizable right panel, with a composer, context bar, terminal dock and surface chooser. Right-panel and terminal visibility/dimensions plus the active surface persist per workspace; sidebar navigation remains global. Workspaces can be organized into project-local sidebar folders with a searchable destination picker, and the CLI/MCP catalog includes active and archived counts; pins stay above the groups, and search and keyboard traversal share their order. Folder headings collapse unpinned active members, with project-local visibility saved in `app.json`; search temporarily reveals matches and hidden rows leave keyboard targets and selections. Shift ranges and keyboard row toggles select several visible workspaces for atomic folder moves, pinning, unpinning, archiving or restoring, including expanded archived rows. Projects are added through one name-and-source-folder modal. Its palette and type bases share the local e1 workspace's token contract. **Not yet visually signed off** (see roadmap M0).

- **The window is live.** The centre column draws the selected workspace's transcript, folded from the daemon's events and followed off its push stream; readable messages can be copied or quoted into the durable draft. Claude and Codex task updates share one bounded live Tasks card, remain searchable after persistence and carry into cross-provider handoffs. Each turn boundary retains the provider, model, reasoning effort and service tier that actually started it. The composer starts an agent or sends a follow-up, picks which agent and model answer, and stops one that is working. Follow-ups that cannot steer the live transport remain as stable queue rows above it; the window, CLI and MCP can edit, remove, reorder or attempt to send them now, and only dispatch makes them transcript history. Codex context readings expose an idle-only manual compaction control; unsupported providers never receive a guessed command. A turn boundary is where a checkpoint was taken, so it is also the way back to it.
- **Scratch workspaces**: `ginka workspace scratch` makes somewhere to work with no repository at all, and a plain folder is its own workspace.

- **English and Japanese.** Every user-visible string is in `locales/app.yml` in both; the language follows `app.json`, then the environment, then English.

- **The review loop.** The right panel separates unstaged and staged diffs, marks replacements word by word, supports file- and hunk-level staging, file and exact-hunk revert, recent commit history, and comments anchored to lines that go back to the agent as one message. File checkboxes, repeatable `ginka commit --path` and MCP `ginka_commit.paths` commit complete selected contents while retaining unrelated partial staging; generated messages use that selection too. Pull is deliberately clean and fast-forward-only so divergence remains an explicit decision. `ginka review`, `stage`, `stage-hunk`, `revert`, `revert-hunk`, `commit`, `history`, `pull`, `push`.
- **Terminals.** A strip of shells per workspace, owned by the daemon, with a bounded scrollback replayed to a window that comes back to them.
- **Finding and editing things.** A files surface shows a bounded, expandable file tree and searches the worktree by path (`nucleo`) and by content (`git grep`) from the same box. Its scope chips can search every active worktree in the selected project and open a hit by switching to its owning workspace. It keeps several independently editable `CodeEditor` tabs with back/forward visit history, previews the live Markdown buffer, finds/replaces, and saves through the daemon without overwriting a newer revision. Installed local language servers provide hover, workspace-local definition jumps across tabs and diagnostics for Rust, TypeScript/JavaScript, Python and Go; an absent server falls back to syntax-only editing. A saved selection can be added to chat as an exact file-line mention; dirty tabs cannot be closed silently. Markdown preview never loads images named by repository text. `ginka files [--limit]`, `ginka project search`, `ginka save` and the MCP file tools expose the same operations. ⌘K reaches every action, panel, surface and workspace by name; the title-bar arrows and ⌘[ / ⌘] traverse bounded project/session history; ⌘1–9 selects a visible session in the current project; ⌘⌥←/→ cycles surfaces.
- **Terminal client.** `ginka tui [session]` lists sessions and follows, answers and stops them in a terminal, and with `--host` those of another machine (`crates/ginka-tui`, `docs/ui.md` §9). It uses the same requests as everything else; starting a session is still `ginka session start`.
- **MCP.** `ginka mcp` serves the same requests to an agent over stdio, so rule 3's third client is real: what a person can do, an agent can — including a **fan-out**, which asks one question in a worktree per attempt. Each agent's bridge knows which session it serves (`GINKA_SESSION`): a **ticket** it raises (`ginka_ticket_raise`) becomes a card above the composer that starts the work in a new session with one click or is dismissed (`ginka tickets …` too), and a `ginka_session_send` to another session arrives signed with the sender's id and how to reply.
- **Other machines.** `ginka host add` registers a machine reached over ssh; `--host` on any command, a window per machine (Settings → Machines, palette) and `host` on the MCP tools that hand work over use its daemon through `ginka daemon stdio`. The registry is `~/.ginka/hosts.json` (`ginka-core::hosts`), the transport `ginka-client::ssh`. Read [`docs/hosts.md`](docs/hosts.md) before touching any of it.
- **Slack.** A bound channel starts or continues a `claude` or `codex` turn on this machine over Socket Mode, and the answer goes back to the thread, with a 👀 while it works and a progress line edited in place. Sessions carry an `origin`; the daemon hosts the connector as a fourth client of the protocol; `ginka slack status` says whether it is connected and why not. `docs/connectors.md` is the design and §12 there is where the code departs from it.
- **Moving a conversation.** `ginka session fork --agent codex` (or `--account`) copies the record onto another agent and hands it a bounded digest of the transcript with its first prompt, because the vendor's thread cannot follow (`ginka-core::handoff`, roadmap §4.4). The window offers ready alternative agents at every completed turn and forks through that exact transcript position, or asks one for a *second opinion* — the same fork with a review request as its first message. `ginka session edit <session> <seq> <text>` (and the pencil on a sent prompt) rewinds to before that prompt and forks onto a fresh thread with the new text, keeping the original.
- **Tabs, fan-out and compare.** Open conversations are tabs across the centre column (⌘T / ⌘W / ⌃Tab), restored on launch. The composer's *Try several ways* fans a prompt out over agents and attempts; the attempts share a branch prefix, which is how the compare view finds them to set side by side, and *Keep* archives the rest.
- **Agents reporting in, and limits waited out.** An agent writes one line of status on its workspace with `ginka_workspace_status` (or a person with `ginka workspace status`), and the sidebar shows it under the row. A turn a usage limit refused holds its queue until the window resets and then resumes itself; the queue card says when. A scheduled job's `--precheck` skips a firing its probe says is pointless. `.worktreeshare` links heavy ignored directories into each new worktree rather than copying them. The **Agents** place in the rail is a board of every agent across projects — Needs you / Working / To review / Idle — and a card opens its conversation. The account picker shows each login's email, organisation and plan where the vendor reports them. A merge or rebase stopped on conflicts goes to the agent in one step (`ginka resolve`, `ginka_resolve_conflicts`, the sidebar row's menu), with a prompt naming the files and how to finish.
- **Review and repair, Orca's way.** `ginka changes --branch [base]` (and MCP `branch`) diffs everything a branch did since it left its base. A commit a hook refused can be handed to the agent with the hook's output (`ginka_fix_commit`, *Ask the agent to fix it* in the commit box). `ginka push --force-with-lease` replaces rewritten history only if the remote has not moved; the window offers it after a refused push. With one provider signed in, a turn's footer offers that provider's other models for a second opinion. Terminals copy their last 400 lines, scrollback included (palette: *Copy terminal context*), and pass a program's OSC 52 clipboard writes on from live output.
- **Smaller loops closed.** `/plan <request>` runs one turn read-only and asks for a plan; the next turn runs in the conversation's own mode. `ginka pr --generate` (and *Create PR, written by the agent*) has an agent write the title and description on its cheap tier. The account chip names a login with more room when the active one is near its wall. A sidebar row whose conversation finished while the reader was elsewhere says *new* until it is opened. Review comments can cover a range of lines (shift-click a second line, `ginka review add --end-line`). `ginka cron add --prompt … --session <id>` (with `--at` for a one-off) is a reminder: the prompt arrives in that conversation, queued if it is busy. `ginka checks <workspace> [--fix]` (MCP `ginka_pr_checks`, `ginka_fix_checks`, and *Fix failing checks* in the Git surface while a pull request is open) reads a pull request's checks and hands the failing ones, with their log links, to the agent. A `ginka://` link (`ginka_core::links`, `ginka link`, MCP `ginka_link`) opens a conversation or fills the composer, and never sends; a second launch hands it to the open window over `window.sock`. `#` in the composer finds a pull request by number, title, branch or author (`ginka prs`, MCP `ginka_pull_requests`) and puts `#12` in the prompt. Editor tabs save themselves a second after typing stops, but never over a file that changed on disk. A project's ⋯ menu mutes its desktop notifications for 1, 4 or 8 hours or until turned back on. `ginka mcp-servers` (MCP `ginka_mcp_servers`, and a list in Settings) shows the MCP servers Claude Code and Codex are configured with outside Ginka; Settings and `ginka mcp-servers add|remove` change them through the vendor's own CLI — never over MCP, so an agent cannot install itself a server. Settings' *Check for updates* and `ginka agents --check-updates` ask npm, on request only, whether a newer agent CLI is out and show the command that updates it; nothing is installed. ⌥⌘↓/⌥⌘↑ step to the next or previous conversation in the list; the palette closes all tabs; a row's menu copies the conversation id the CLI and MCP take. `keymap.json` in the state directory rebinds shortcuts (`[{"keys": "cmd-shift-b", "action": "toggle_sidebar"}, {"keys": "cmd-b", "action": null}]`; the action names are `ginka_ui::keymap::ACTIONS`). A changed image can be shown as it was beside as it is — in the staged and unstaged changes and in a commit's or a turn's (*Show the images*, `ginka image-diff`, MCP `ginka_image_diff`). In a worktree diff, an added line an agent's turn wrote — and nobody has edited since — carries a ✦ (`DiffLine.by_agent`). In the file surface a single click previews a file in a reusable tab; a double click or an edit keeps it.
- **Watching a pull request.** `ginka watch-pr <workspace> [--off] [--session]`, MCP `ginka_watch_pr` (which wakes the session that asked) and *Watch PR* send a conversation the news on its branch's pull request, only while it is idle (`ginka-core::pr_watch`, `service::pr_watch`, read every minute off the lock). What people wrote is never put into the message, and only those who can push count: anyone can comment on a public repository.
- **Stacked pull requests.** `ginka stack new|set|unset|restack [--push]`, MCP `ginka_stack_create` / `ginka_stack_set` / `ginka_restack`, *New worktree on top…* in the row menu and *Restack* in the Git surface (`ginka_core::stack`, `workspace_stacks`, `ginka_ui::stack`). The recorded parent and the commit the branch was put on are its base for the branch diff and the pull request (`Service::base_of`, `pull_request_base`); a restack checks every branch before it moves any, and reserves the worktrees meanwhile.
- **Cloning and publishing.** `ginka project clone <url|owner/name> [path]` and `ginka project publish <project> [--name] [--public]` (`ginka-core::clone`); neither is offered over MCP.
- **A project's other folders.** `Project::folders`, edited with `ginka project folders <project> [--add] [--remove]` or the project dialog; `SessionSpec::folders` reaches each agent in its vendor's own way. A new worktree workspace gets a worktree of each that is a repository (`ginka_core::repositories`, `workspace_repositories`), addressed as `<workspace>@<name>` by the Git and file requests (`Service::checkout_of`); conversations are the workspace's (`Service::worktree`). Checkpoints are taken in parts, undone and restored together. A folder without such a row is worked in where it is, outside undo. Editing the folders is not offered over MCP.
- **Moving a conversation.** `MoveSession` (`ginka session move`, MCP `ginka_session_move`, *Move conversation to…* in the row menu and palette, `ginka_ui::moving`) puts a conversation in another workspace of any project; files and checkpoints stay, and the next turn is handed `handoff::relocated`.
- **Citing a conversation.** `@"chat:title #id"` in a prompt, or `…/seq` for one message, gives the agent a digest of that conversation or the message (`ginka_core::citations`); the composer's `@` offers them and *Cite elsewhere* under a message copies one. Resolved with skills and `@name:path` as the prompt goes out (`skill_calls`).
- **Naming a model.** `@"model:agent/model"` in a prompt tells the agent what `ginka_session_start` takes for that model (`ginka_core::model_mentions`), and changes nothing else. The composer's `@` offers the models of installed, signed-in agents.
- **Quick commands.** `ginka quick list|add|remove|run`, `ginka_quick_commands` / `ginka_quick_run` over MCP, the dock's ▶ menu, the palette and Settings: a saved shell command runs in a terminal named after it, a saved prompt is sent through the composer. Project setup commands run in a "setup" terminal once the worktree exists.
- **Worktree setup.** `.ginka/config.json` in each repository of a project names untracked files to copy and commands to run in a new worktree (`ginka_core::setup`). The commands wait until the user allows exactly those lines (`setup_trust`): the strip over the composer, *Worktree setup…* in the project's menu, or `ginka project setup <project> [--allow]`; `ginka workspace skip-setup` goes without. Not offered over MCP.
- **Conversation commands.** `/goal <objective>` keeps the agent working toward an objective until it is met; `pause`, `resume` and `done` act on it. `/fork [message]` carries the conversation on in a new one. `/side [question]` starts a related conversation and `/btw <question>` a read-only aside; `Session.side_of` says what an aside belongs to, and the window reads one in a card over its conversation. `/review [what]` runs one read-only turn that reviews the uncommitted changes, `/init` has `AGENTS.md` written, and `/compact` makes room in the agent's context; a command file named `review` or `init` replaces Ginka's. Ginka handles these before provider dispatch for the window, CLI and MCP alike. `.claude/commands` files are expanded for agents that do not read them (`ginka_core::commands::expand`), and the commands an agent reports are listed as `CommandScope::Provider`. The window's own (`/model`, `/diff`, …) are `ginka_ui::slash::Action` and never reach the daemon; `ginka_ui::slash` decides what the `/` menu holds and `src/shell/slash.rs` draws it. The conversation chip and command palette can switch among conversations in the current workspace.
- **Merging the winner.** `ginka workspace merge <workspace> [--into] [--message]`, `ginka_workspace_merge` and the compare view's *Merge* merge an attempt into the branch the project is on, in that checkout, refusing a dirty one and aborting a conflict.
- **Scheduled jobs.** `ginka cron list|add|remove|run|runs`, `ginka_cron_*` over MCP and Settings → Scheduled: a prompt as a new conversation or a command in a terminal, on a cron schedule on the daemon host's clock, skipped while the last run is still going (`ginka-core::cron`).
- **Pricing.** The daemon fetches the public per-token rate table at most daily into `rates.json`; usage totals price what vendors did not and say so (`estimated`, `unpriced`), and Reports marks estimates with ≈.
- **Transcript and review.** The transcript is a virtualized GPUI `list` that follows its tail; diffs can be read unified or side by side (`ginka_ui::split_diff`).
- **Projects.** `ginka project label|move` and the rail's ⋯ menu rename and reorder projects; reconciling prunes worktrees deleted by hand, and a forced removal goes through a lock.
- **Robustness.** A panic writes `crash-<process>-<unix>.log` into the logs directory; the daemon reads `settings.json` again when it is edited by hand.
- **Usage outside Ginka.** The daemon reads Claude Code's and Codex's own session logs from a watermark per file (`usage::scan`) and Reports adds by-model and by-project rows; `scan_vendor_logs: false` turns it off.
- **Skills and terminals from the CLI.** `ginka skills install` puts `ginka-start`, `ginka-chat`, `ginka-terminal`, `ginka-browser` and `ginka-loop` (`skills/`) where Claude Code and Codex read skills; `ginka terminal list|open|send|read|close` drives the daemon's terminals.
- **Agents in the browser.** `ginka browser …` and `ginka_browser` open, read, click, type and evaluate in a workspace's browser. The daemon only carries the ask (`ginka-core::browser_calls`); the window takes it and asks for each origin. The DOM bridge lives in `ginka-ui/src/browser_agent.js`. On macOS a private CEF observer handles captures and diagnostics in `src/browser/devtools.rs`, with native pointer input through the same host. See `skills/ginka-browser/SKILL.md` for CLI and MCP actions.
- **Browser history.** The address bar completes from the workspace's history by frecency (`browser_history`).
- **Cleanup of archived folders.** `cleanup_archived_days` (off by default) lets the daemon remove the worktrees Ginka made for archived workspaces (`service::cleanup`, run hourly off the lock). `ginka-core::cleanup` decides from git whether anything would be lost and keeps whatever is in doubt; never pass `--force` there. The row stays with `cleaned_at` set, `Service::worktree` refuses work in it, and restoring or a message makes the folder again.
- **Linux archive.** `scripts/package-linux` and its `install.sh`; `scripts/test-package-linux` in CI.
- **ACP agents.** Gemini CLI, OpenCode, GitHub Copilot, Grok Build, Kimi Code and Qwen Code are driven over the Agent Client Protocol by one driver (`driver::acp`); a driver writes back to its agent through `ParseState::outbox` and opens a turn with `AgentDriver::begin`. An agent is added with recordings of its real CLI (`tests/acp_agents.rs`). The model and effort are set on the open conversation before the prompt, and one the agent does not list fails the turn. What it lists is kept from every turn (`ginka-core::agent_models`), and an empty conversation is opened to ask only while nothing is known.
- **Agents from the ACP registry.** `ginka-core::acp_registry` reads the public registry when asked, installs a release into `~/.ginka/acp/<id>/<version>` (never the user's toolchain, never over an earlier release) and keeps it in `settings.json` → `acp_agents` once it has answered `initialize`; `AcpDriver::from_registry` drives it. An entry Ginka drives itself is in `COVERED` and cannot be installed twice: add one there with every new driver. One that can neither load nor resume a conversation is told the transcript every turn (`AgentDriver::remembers`). Installing is the user's: no MCP tool does it.
- **The built-in agent.** `crates/ginka-agent` (provider `ginka`) is a program of its own: an ACP server on `kirin-core`'s turn engine, with our Responses API client, tools, session files and key store. The daemon finds it beside itself (`AcpDriver::built_in`) and treats it as any ACP agent, plus what only our own can promise: the access mode on its command line, standing approval of exact commands, cumulative usage, a home per login, and standing approval of Ginka's own tools. It starts the MCP servers it is handed (`src/mcp.rs`) with the first prompt; a tool of ours that only reads belongs in `READ_ONLY` in `ginka-core::mcp`, and nothing else does. Its key goes in through `login --with-api-key` on stdin; no command prints it. Only `kirin-core` may be depended on: the other kirin crates link another SQLite. A development build needs `cargo build -p ginka-agent`.
- **One daemon per state directory.** `daemon.lock` is held for the daemon's life; a second daemon exits on it and a client that finds it held waits rather than starting another.
- **Branches.** `ginka workspace branches|checkout [--create]` and the same over MCP; the context-bar branch picker uses those requests to search, switch or create. A checkout changes the branch column and nothing else (rule 4).
- **Semantic indexing.** `ginka workspace index`, the palette, and the context-bar index status use the same daemon operation. `WorkspaceSummary.indexed` is the daemon-host filesystem truth; the command runs in a visible daemon terminal.
- **Conversation search.** `ginka session search`, the MCP request, ⌘F and the command palette use the same daemon-side transcript search. The window restricts results to the open session, moves through them in transcript order and jumps to the folded block that owns each persisted sequence.
- **Similarity search.** With `similar_search` on, the daemon keeps vectors of what was said and of each project's own checkout in `~/.ginka/similar`, a database of its own that may be deleted (`ginka_core::similar`; `Similar::tend` runs on a thread of its own from the daemon's loop). `SearchSimilar` answers off the service's lock for *Search everywhere*, `ginka similar` and MCP `ginka_similar`; `SimilarState` says how far it is. The model, ruri-v3-30m, runs in `crates/ginka-embed`, which is checked against another implementation's answers in its tests. No text is stored, only where it is.
- **Commit messages (N9).** `ginka commit <workspace> --generate` has an agent write the subject on its cheap tier; the daemon pushes it as `CommitMessageGenerated` and the CLI commits with it. MCP `ginka_generate_commit_message` returns the generated message without committing. Both accept selected-file scope; request ids keep simultaneous clients' results separate and prevent a late result from overwriting another workspace's draft.
- **Suggested prompts.** With `suggest_prompts` on, the window asks (`SuggestPrompt`) what the user might say next when a turn ends in the conversation on screen, and offers the `PromptSuggested` answer in the empty composer; `ginka session suggest <session>` asks for one. Every one-off question to an agent goes through `commit::ask_cheap`.
- **Access mode (N2).** `session start --access read-only|ask|auto|full`, the same over MCP except `full`, which only a person gives, and a chip in the composer. Stored on the session and used by every follow-up; the user changes it for later turns from the same chip or with `session access`, which is not offered over MCP and is refused for a conversation from a chat channel. Claude gets `--permission-mode` and asks about anything the mode does not allow; Codex gets a sandbox and an approval policy (`read-only`+`on-request`, `workspace-write`+`on-request`, `workspace-write`+`never`, `danger-full-access`+`never`) and asks the same way.
- **Interactive responses.** Ask-user, plan and permission events pause a session; answers from the cards or composer, `session respond`, MCP, and Slack are validated against the open request and delivered into the live transport. A scripted driver pins the loop; of the shipped drivers, ACP raises permission requests as questions and Claude raises tool approvals (Allow/Deny), `AskUserQuestion` and `ExitPlanMode` over its stdio control protocol (`driver::claude::control`); Codex runs over `codex app-server` and raises command and file-change approvals and `requestUserInput` questions (`driver::codex_app`), with `codex exec` kept behind `agents.codex.transport = "exec"`.
- **Skills.** `ginka skills list|enable|disable|create`, `ginka_skills` and `ginka_skill_create` over MCP, and the **Skills** surface manage the agents' own skills across every ecosystem's roots, under the home and under each project (N11). Duplicate installs are one row and its toggle changes every copy without deleting any; the window searches names, descriptions, roots and paths, filters by scope/state, copies daemon-host paths, and creates new skills in a shared user or project root.
- **One conversation with the vendors' CLIs.** `ginka import` (palette: *Import conversations from the CLIs*) lists and brings in what `claude` and `codex` keep, over every login; `ginka session resume [--run]` and the palette carry a session on in the CLI; what was said there is read back when the session is opened or sent to, or its terminal closes (`docs/accounts.md` §5.1, `ginka-core::cli_sessions`).
- **Accounts.** Several logins per provider (`docs/accounts.md`, N17): `ginka account add|list|login|select|remove|refresh`, `session start --account`, an *Add a login…* row in the pickers, and an account chip in the composer when a provider has more than one. The selected account persists per provider for future chats across UI, CLI and MCP; a login shares the provider's conversations unless added `--isolated` (links into the default directory, `ginka-core::account::share`), so an idle chat switches login in place and keeps its vendor thread (`ginka session switch`, the account picker). A separate usage chip stays visible with one login too, combining the active session's live token count, provider-reported current context occupancy and the tightest rate-limit window. A session records the login it ran on, usage is filed by it, and each login's rate-limit windows — Codex's through its app server, Claude's through its `get_usage` control request — are shown beside the choice and on the **Reports** surface.
- **Browser and visual feedback.** On macOS and Windows the Browser surface keeps up to eight browser tabs per workspace with navigation and inspect mode. Selecting a DOM element captures bounded HTML, curated CSS, accessibility, geometry and source context for review in the composer; the browser screenshot shortcut, history and find remain. Image attachments can be marked with pen, highlight, arrows, shapes or text and return as a self-contained SVG attachment.

What is *not* there yet: dockable/persisted centre and right surfaces (M4), draggable terminal splits, plan approval from a shipped transport, and tested drivers beyond `claude`, `codex` and the ACP agents (M5).

**The domain layer for N1–N14 has landed ahead of its milestones** (roadmap §3.3), test-first and with no UI on top of it yet:

| Module | What it decides |
| --- | --- |
| `ginka-protocol::provider` | provider kinds, access modes, the model/effort/tier vocabulary, and when an option change forces a restart |
| `ginka-protocol::session` | the two title fields and their precedence |
| `ginka-core::driver` | the session traits, the steer-or-queue policy, and `apply_session_options` |
| `ginka-core::composer` | completion triggers, provider+disk command merge, the bounded `@file` index |
| `ginka-core::checkpoint` | three refs per turn, turn diffs, rewind |
| `ginka-core::review` | diffs by source, including "this turn" |
| `ginka-core::commit` | the cheap-tier policy, the prompt, the commit path |
| `ginka-core::transcript` | sessions, messages and daemon-side search |
| `ginka-core::skills`, `::blob`, `::attachment`, `::usage` | the skill library, image externalisation, uploads, cost and plan headroom |
| `ginka-core::handoff` | the digest a conversation is moved to another agent with, and what it keeps when it does not fit |
| `ginka-core::tools` | which MCP servers an agent is handed, and how each driver puts them on its command line |

`ginka-core::driver::testing::ScriptedSession` is how session behaviour is tested — never a live vendor CLI.

## Commands

```bash
cargo run                                   # the desktop app
cargo run --features github                 # …with the local e1 GitHub client as its Inbox
cargo run -p e1                            # the standalone e1 app
cargo run -p aws                           # standalone AWS/SQS client
cargo test --workspace                      # run this rather than `-p`: the CLI's
                                            # tests start the daemon binary next to it
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
node scripts/test-browser-agent.cjs         # optional DOM checks with Playwright and Chromium

cargo run -p ginka-cli -- doctor            # where state lives and whether it is healthy
cargo run -p ginka-cli -- daemon status
cargo run -p ginka-cli -- project add .
cargo run -p ginka-cli -- workspace new <project> <branch>
cargo run -p ginka-cli -- workspace archive <workspace> [--restore]
cargo run -p ginka-cli -- workspace folders <project>          # active and archived counts
cargo run -p ginka-cli -- workspace folder <workspace> [name]  # omit the name to clear
cargo run -p ginka-cli -- workspace folder-many <project> <workspace>... --name Review  # omit --name to clear all
cargo run -p ginka-cli -- workspace pin-many <project> <workspace>... [--off]  # atomic pin/unpin
cargo run -p ginka-cli -- workspace archive-many <project> <workspace>... [--restore]  # atomic archive/restore
cargo run -p ginka-cli -- session start <workspace> "<prompt>" --model <model> --reasoning-effort high --service-tier priority --access auto
cargo run -p ginka-cli -- session options <session> --model <model> --reasoning-effort high --service-tier priority
cargo run -p ginka-cli -- session respond <session> <request-id> "<answer>"
cargo run -p ginka-cli -- account add codex-work --provider codex --label Work
cargo run -p ginka-cli -- account login codex-work   # the vendor's sign-in, here
cargo run -p ginka-cli -- account select codex-work  # future Codex sessions use it
cargo run -p ginka-cli -- account list               # signed in, and headroom
cargo run -p ginka-cli -- settings providers          # provider availability and executable overrides
cargo run -p ginka-cli -- settings provider codex --disable  # disable future Codex turns
cargo run -p ginka-cli -- session log <session>
cargo run -p ginka-cli -- tui [session]               # follow and answer in this terminal
cargo run -p ginka-cli -- session queue <session>     # list pending follow-ups
cargo run -p ginka-cli -- session queue-edit <session> <id> "replacement"
cargo run -p ginka-cli -- session queue-remove <session> <id>
cargo run -p ginka-cli -- session queue-move <session> <id> <zero-based-index>
cargo run -p ginka-cli -- session queue-send-now <session> <id>
cargo run -p ginka-cli -- session queue-add <session> "<text>"      # queue even where it could steer
cargo run -p ginka-cli -- session queue-interrupt <session> <id>    # stop the turn, send this next
cargo run -p ginka-cli -- session queue-pause <session> [--resume]  # hold or let go
cargo run -p ginka-cli -- session queue-clear <session>
cargo run -p ginka-cli -- session compact <session>
cargo run -p ginka-cli -- checkpoint list <workspace>
cargo run -p ginka-cli -- checkpoint undo <checkpoint> # guarded turn undo, preserving pre-turn staging
cargo run -p ginka-cli -- --json project list   # the protocol's own shapes, for agents
cargo run -p ginka-cli -- mcp                   # serve those shapes to an agent over MCP
cargo run -p ginka-cli -- slack status          # the Slack connector, and why it is not running
cargo run -p ginka-cli -- slack allow U01ABC2   # let one more member speak to it
cargo run -p ginka-cli -- session fork <session> --agent codex   # move a conversation to another agent
cargo run -p ginka-cli -- skills list           # the agents' own skills, and whether each is on
cargo run -p ginka-cli -- skills create deploy-check --description "Check deployments" --body "# Deploy check" [--project <project>]
cargo run -p ginka-cli -- workspace branches <workspace>          # and `checkout <branch> --create`
cargo run -p ginka-cli -- commit <workspace> --generate           # an agent writes the message
cargo run -p ginka-cli -- commit <workspace> "Selected files" --path src/a.rs --path src/b.rs # preserve other staging; also accepts --generate
cargo run -p ginka-cli -- commit <workspace> --amend [message]    # fold into an unpushed last commit
cargo run -p ginka-cli -- workspace status <workspace> "waiting on CI"  # the sidebar's status line
cargo run -p ginka-cli -- cron add <project> <name> --schedule @hourly --shell '…' --precheck 'test -n "$(gh pr list)"' 
cargo run -p ginka-cli -- pull <workspace>                        # clean fast-forward only
cargo run -p ginka-cli -- pr <workspace> [--draft]                # push and open a PR with gh
cargo run -p ginka-cli -- changes <workspace> --commit <id>       # what one commit did
cargo run -p ginka-cli -- changes <workspace> --turn <checkpoint> # what one completed turn changed
cargo run -p ginka-cli -- notes list [--project <p>]              # and add|show|edit|remove
cargo run -p ginka-cli -- attach <path>                            # store an image for a note
cargo run -p ginka-cli -- attachment-image <reference>             # read its verified data URL
cargo run -p ginka-cli -- history <workspace>                     # bounded recent commits
cargo run -p ginka-cli -- stage-hunk <workspace> <path> '<header>' # exact partial stage
cargo run -p ginka-cli -- revert-hunk <workspace> <path> '<header>' # exact partial discard
cargo run -p ginka-cli -- workspace index <workspace>            # zg index, so agents get semantic search
cargo run -p ginka-cli -- project search <project> <query>       # search every active worktree
cargo run -p ginka-cli -- --json show <workspace> <path>         # includes the revision required to save
cargo run -p ginka-cli -- save <workspace> <path> --expected-revision <revision> < replacement
cargo run -p ginka-cli -- open-editor <workspace> <path> [--line <one-based>] # on the daemon host

cargo run -p ginka-protocol --features export --bin export-types   # TypeScript bindings
```

`cargo clippy`/`cargo test` on the whole workspace also builds the GPUI app; the domain crates alone are
`cargo test -p ginka-core -p ginka-protocol`, which is the fast loop.

`GINKA_HOME` overrides `~/.ginka`; point it at a temp directory rather than testing against your real state, and at a directory of its own (`GINKA_HOME=~/.ginka-dev scripts/dev-macos`) to keep a development build — and the daemon it starts — apart from a release install's. `GINKA_LOG` sets the tracing filter.

## Layout

```
ginka/
├─ Cargo.toml           # workspace root; the GPUI binary lives here
├─ src/                 # GPUI app: views only -- shell, sidebar, surfaces
├─ crates/
│  ├─ ginka-protocol/   # serde wire types shared by every process; ts-rs export
│  ├─ ginka-core/       # domain: projects, worktrees, sessions, drivers, git,
│  │                    # checkpoints, and the daemon's request handling
│  ├─ ginka-daemon/     # binary: WebSocket RPC server, owns SQLite + processes,
│  │                    # hosts the Slack connector
│  ├─ ginka-client/     # async RPC client used by the app and the CLI
│  ├─ ginka-view/       # view models with no toolkit, shared by app and TUI
│  ├─ ginka-tui/        # `ginka tui`, the terminal client
│  ├─ ginka-cli/        # binary: the `ginka` command
│  ├─ ginka-embed/      # the model behind similarity search: tokenizer, inference
│  └─ ginka-agent/      # binary: the built-in agent, an ACP server on kirin-core
├─ db/migrations/       # SQL migrations, embedded at compile time
├─ locales/app.yml      # every user-visible string, en and ja side by side
├─ assets/themes/       # design tokens (dark.json, light.json)
├─ assets/icons/        # app-owned icons, layered over the toolkit's set
└─ docs/
```

## Architectural rules

These are load-bearing. Violating them creates work that has to be undone.

1. **The daemon owns all state.** SQLite, agent processes, PTYs and git operations live in `ginka-daemon`. The GPUI app holds view state only and must be killable at any moment without losing anything.
2. **Domain logic belongs in `ginka-core`, not in `src/`.** If it can be tested without a window, it must live where it can be tested without a window.
3. **The CLI and the UI speak the same protocol.** Never add a capability to the UI through a private path. If the UI can do it, `ginka-cli` and the MCP server can do it too — this is what lets agents drive the app.
4. **A workspace is a git worktree, keyed by an immutable `name`, never by the live branch.** An agent switching branches inside a worktree must not re-key anything.
5. **Streaming surfaces are virtualized from the first commit.** Chat transcripts and terminal output are the two places the performance budget (roadmap §6.2) gets lost.
6. **Every driver normalizes into one `AgentEvent` stream.** Vendor-specific shapes stop at the driver boundary; nothing above `ginka-core::driver` knows whether it is talking to Claude Code or Codex.
7. **Local-first.** No feature may require an account or a remote service.
8. **Testable UI code goes in `ginka-ui`, never in `src/`.** `rustc` overflows its stack expanding `#[test]` in a crate that also holds the toolkit's builder chains, so a test next to a view does not merely offend rule 2 — it fails to compile.
9. **`gpui-component` is the only linked UI toolkit, and it owns the `gpui` rev.** Never add a second GPUI component library and never pin `gpui` directly — `bezel` and `gpui-component` link incompatible forks of GPUI (`bezel-gpui 0.3.8+zed.82aeef` vs `gpui 0.2.2` from zed git), so mixing them does not compile. See roadmap §4.6.
10. **No view hardcodes a colour, radius or duration.** Everything resolves through the theme tokens in `docs/ui.md` §2.
11. **Nothing waits on the network, a hook or a whole repository with the service locked.** The daemon serves every client through one `Service` mutex. A request that pushes, fetches, commits, checks out, searches or reads `git status` across worktrees goes through `Service::begin`'s split (`service::handle_shared`): resolve under the lock, wait without it, record under it again. A test with a hook or fsmonitor that waits pins each one.

## UI stack

- **Linked:** [`gpui-component`](https://github.com/longbridge/gpui-component) — dock layout (resizable panels, draggable tabs), virtualized list/table, `CodeEditor` with tree-sitter + LSP, markdown, charts, sidebar, webview.
- **Design reference, not a dependency:** [`bezel`](https://bezel.gallery/) ([crabtalk/bezel](https://github.com/crabtalk/bezel)). Where it is genuinely ahead — the glass/vibrancy theme, animated agent status orbs, composer slash-command and link handling, motion helpers — **look at it and build ours**. Its licence would permit copying; we still do not, and its code targets a different `gpui` fork anyway. Do not add it to `Cargo.toml`; see rule 9.
- **Ours by design:** agent status glyphs, the glass theme layer, transcript event views (tool cards, reasoning, plan approval, ask-user, diff sidecars), and the terminal view. `docs/ui.md` §5.
- Before writing any widget, check `gpui-component`'s gallery for an existing one.

## Conventions

- **Rust edition 2024.** `cargo fmt` and `cargo clippy -D warnings` must pass; CI enforces both.
- **`gpui` comes in transitively via `gpui-component`.** Bump the toolkit, never GPUI directly, and do it as its own PR.
- **Errors:** `anyhow` at binary boundaries, typed errors (`thiserror`) inside `ginka-core` and `ginka-protocol`.
- **Async:** `smol` and GPUI's executor. Do not introduce a second reactor without a note in the roadmap's decision log.
- **Tests:** test-first for anything with a decision in it — the test says what the rule is, and the awkward cases (a refused steer, a hand edit between turns, an unpriced model) are the point. Every bug fix lands with a regression test. Agent-session behaviour is tested against `ScriptedSession`, never a live vendor CLI; git behaviour against a real repository in a temp directory (`crates/ginka-core/tests/support`).
- **i18n:** user-visible strings go through `rust-i18n`. `en` and `ja` are both maintained.
- **a11y is a rule, not a polish pass.** Every control reachable by mouse is reachable by keyboard with visible focus; decorative animation honours the system reduce-motion setting; nothing encodes meaning in colour, hover or motion alone. Roadmap §6.4.
- **English in the repository.** Code, comments, docs, commit messages and pull requests are written in English, no matter what language the conversation that produced them was in.
- **Commits and pull requests:** imperative subject, explain *why* in the body. Reference the roadmap milestone when the change advances one. A PR description says what changed and what it is for, in the same voice as the commit.
- **Comments are rustdoc.** Every public item — module, type, trait, function, field, variant — carries a `///` comment; every crate and module root carries a `//!` header saying what lives there and what it owns. Document what a caller must know: invariants, panics, errors, units, and the constraint that made the code look the way it does (why the workspace id is derived from `name`, why a poll is throttled). Do not restate what the signature already says, and do not leave a public item undocumented because it looks obvious.

## Working agreements for agents

- When a change alters architecture, data model, or scope, **update `docs/roadmap.md` in the same change** — including the decision log at the bottom. When it alters layout, tokens or component choices, update `docs/ui.md`.
- Do not silently expand scope. The roadmap's §3.2 non-goals and the milestone ordering are deliberate; if something seems missing, it is probably deferred on purpose.
- Prefer reading prior art for behaviour before designing from scratch — Band and the other open agent clients have already hit the edge cases (worktree sync, terminal reattach, session resume). **Read them; write our own.** Take the requirement away from the reading and implement it here; do not copy, port or paraphrase a file with it open. Most of that prior art is GPL-3.0, so copying would settle the licence question (roadmap Q3) by accident — but the rule holds for permissively licensed code too, because an implementation we did not write is one we cannot debug.
- The requirements that constrain interfaces live in roadmap §3.3 as N1–N17. If you are about to design something that sounds like one of them — steering, session options, checkpoints, attachments, titles, updates — read that row first.
- Keep this file and `CLAUDE.md` truthful. If you add commands, add them here once they actually work.
