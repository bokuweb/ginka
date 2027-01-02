# The `ginka` command

Every operation the window offers, from a terminal or a script. The command
talks to the daemon, starting it when it is not running; `--json` on any
command prints the daemon's own answer instead of a table. In a checkout
the command is built as `ginka-cli`.

`--host <NAME>` on any command asks the daemon on another machine instead,
over ssh ([`hosts.md`](hosts.md)); `ginka host add` registers one.

This page lists every command. `ginka <command> --help` says the rest.

## `ginka doctor`

Report where Ginka keeps its state and whether that state is healthy

`ginka doctor`

It also says which `git`, `gh` and agent CLIs it can run and their versions, or what a missing one costs. It reads the state directly and starts nothing, so it works when the daemon will not start.

## `ginka daemon`

Inspect and control the background daemon

- `ginka daemon status` — Report whether a daemon is running, and where
- `ginka daemon start` — Start a daemon if there is not one already
- `ginka daemon stop` — Ask the running daemon to exit. Agents it is running are stopped
- `ginka daemon stdio` — Carry a connection to the daemon over stdin and stdout, starting it if needed. What `--host` runs on the other machine

## `ginka host`

Other machines with Ginka on them, reached over ssh ([`hosts.md`](hosts.md))

- `ginka host add` — Register a machine and say whether its daemon answers (`ginka host add <NAME> [<USER@MACHINE>]`). `--ginka <PATH>` when it is not on the `PATH` ssh gives; `--no-agents` to keep it from agents
- `ginka host list` — List the registered machines
- `ginka host check` — Connect to one machine, or all, and report what each has; fails if one does not answer (`ginka host check [NAME]`)
- `ginka host remove` — Forget a machine. Nothing on it is touched (`ginka host remove <NAME>`)

## `ginka machine`

What the daemon's machine has to work with: platform, processors, memory and GPUs

`ginka machine`

## `ginka project`

Manage registered projects

- `ginka project add` — Register a repository or folder
- `ginka project clone` — Clone a repository and register it (`ginka project clone <URL> [PATH] [--label <LABEL>]`). The address is what `git clone` takes, or `owner/name` for one on GitHub; without a path it goes into the current directory
- `ginka project publish` — Make a GitHub repository for a project that has no `origin` and push its current branch there, with `gh` (`ginka project publish <PROJECT> [--name <NAME>] [--public]`). Private unless `--public`
- `ginka project list` — List registered projects
- `ginka project search` — Find literal source lines across every active workspace (`ginka project search <PROJECT> <QUERY>`)
- `ginka project remove` — Forget a project. Its files are left alone (`ginka project remove <PROJECT>`)
- `ginka project label` — Name a project the way you group it; an empty label clears it (`ginka project label <PROJECT> <LABEL>`)
- `ginka project folders` — The other folders a project's agents may read and change, and have in each new worktree (`ginka project folders <PROJECT> [--add <FOLDER>]... [--remove <FOLDER>]...`). A new workspace gets a worktree of every one that is a repository; any other folder is changed where it is
- `ginka project setup` — What each of a project's repositories wants done in a new worktree, by its `.ginka/config.json` (`ginka project setup <PROJECT> [--allow]`). Its commands run only once `--allow` or the window lets them, and a changed file is asked about again
- `ginka project move` — Put a project at a position in the order, 0 first (`ginka project move <PROJECT> <INDEX>`)

## `ginka workspace`

Manage workspaces, which are git worktrees

- `ginka workspace skip-setup` — Leave a workspace without the setup it waits for (`ginka workspace skip-setup <WORKSPACE>`)
- `ginka workspace list` — List workspaces, reconciling against git first. A workspace's other repositories stand under it as `@<name>`; `<workspace>@<name>` names one to `changes`, `commit`, `push` and the other Git commands
- `ginka workspace new` — Create a worktree on a new branch (`ginka workspace new <PROJECT> <BRANCH>`)
- `ginka workspace scratch` — Make somewhere to work with no project at all
- `ginka workspace remove` — Remove a workspace's worktree (`ginka workspace remove <PROJECT> <NAME>`)
- `ginka workspace branches` — List the repository's local branches, and where each is checked out (`ginka workspace branches <WORKSPACE>`)
- `ginka workspace checkout` — Check a branch out in a workspace. The workspace keeps its id (`ginka workspace checkout <WORKSPACE> <BRANCH>`)
- `ginka workspace merge` — Merge a workspace's branch into another — by default the branch the project is on. A conflict is aborted and named (`ginka workspace merge <WORKSPACE>`)
- `ginka workspace index` — Build zvec-grep's index for a workspace, here in this terminal, so agents started in it get semantic search. Needs `zg` on PATH (`ginka workspace index <WORKSPACE>`)
- `ginka workspace snooze` — Put a workspace aside (`ginka workspace snooze <WORKSPACE> [--for 3h]`). Without `--for` it stays aside until woken; `--off` wakes it. Its agent goes on working, and a question, a failure or a message wakes it early
- `ginka workspace pin` — Pin a workspace so it sorts first (`ginka workspace pin <WORKSPACE>`)
- `ginka workspace pin-many` — Pin 1–256 project-local workspaces atomically (`ginka workspace pin-many <PROJECT> <WORKSPACE>... [--off]`). Use `--off` to unpin every target; archived rows are accepted and invalid targets reject the whole batch.
- `ginka workspace folders` — List a project's assigned folders, sorted by exact label, with active and archived membership counts (`ginka workspace folders <PROJECT>`). Includes archived-only folders; empty folders disappear when their last member is cleared.
- `ginka workspace folder` — Assign a project-local sidebar folder, or clear it by omitting the name (`ginka workspace folder <WORKSPACE> [NAME]`). Folder labels stay with the workspace across branch changes and archive/restore; they do not move files.
- `ginka workspace folder-many` — Assign or clear one folder for 1–256 workspaces in a project atomically (`ginka workspace folder-many <PROJECT> <WORKSPACE>... [--name <NAME>]`). Omit `--name` to clear the labels; an invalid target rejects the whole batch.
- `ginka workspace archive` — Archive a workspace without removing its worktree or conversation (`ginka workspace archive <WORKSPACE>`)
- `ginka workspace archive-many` — Archive 1–256 project-local workspaces atomically (`ginka workspace archive-many <PROJECT> <WORKSPACE>... [--restore]`). Use `--restore` to restore every target; mixed active and archived rows are accepted and invalid targets reject the whole batch. Worktree files, running agents, conversations, pins and folders are preserved.
- `ginka workspace cleanup` — Say what the cleanup rule would do with each archived workspace's folder, and why one stays (`ginka workspace cleanup [PROJECT]`). It removes nothing; `ginka settings set cleanup_archived_days <DAYS>` turns the rule on, and 0 turns it off.
- `ginka workspace status` — Write the line of status the sidebar shows under a workspace, or clear it by giving none (`ginka workspace status <WORKSPACE> [NOTE]`)

## `ginka agents`

Report which agent CLIs this machine has, and whether they are usable, and install others from the ACP registry

`ginka agents [--check-updates] [--models]`

`--check-updates` asks npm for each installed agent CLI's latest release and prints the command that updates it; nothing is installed. Agents from the ACP registry are compared with the release it names.

`--models` prints the models of each installed agent as `--model` takes them, with the reasoning efforts `--reasoning-effort` takes for each. Agents reached over ACP list theirs when a conversation opens: Ginka opens an empty one the first time, and keeps the list from every turn after that.

- `ginka agents registry` — List the agents of the public [ACP registry](https://agentclientprotocol.com/registry), and which are installed (`ginka agents registry [QUERY]`). `GINKA_ACP_REGISTRY` names another address for it, as the daemon was started with
- `ginka agents install` — Install an agent from the registry into Ginka's own directory, or update it (`ginka agents install <ID>`). What is run is its maker's; Ginka has not tested it. npm packages need `npm`, PyPI ones `uv`, zip archives `unzip`. It is kept once it has been started and has answered
- `ginka agents remove` — Take it out again (`ginka agents remove <ID>`). Its conversations stay. Refused while it works
- `ginka agents login` — Sign in to an installed registry agent, here in this terminal (`ginka agents login <ID> [--method <METHOD>]`). The agent names its ways to sign in and goes through the chosen one itself

## `ginka account`

Manage logins: several per provider, each in a directory of its own

- `ginka account list` — List every login, with whether it is signed in and the latest reading of its rate-limit windows
- `ginka account add` — Add a login for a provider (`ginka account add --provider <PROVIDER> <ID>`). It shares conversations with the provider's default login, so any of them can be carried on from either; `--isolated` keeps them apart. `--home ~/.claude_personal` uses a directory that already holds a login
- `ginka account reset` — Spend one of the resets a login has earned, opening its rate-limit windows early (Codex) (`ginka account reset <ID>`)
- `ginka account share` — Let an isolated login share the provider's conversations, moving the ones it has over to them (`ginka account share <ID>`)
- `ginka account remove` — Forget a login. Its directory — the vendor's sign-in — is kept unless asked otherwise (`ginka account remove <ID>`)
- `ginka account select` — Select the login future sessions of its provider use (`ginka account select <ID>`)
- `ginka account login` — Run the vendor's own sign-in for a login, here in this terminal (`ginka account login <ID>`)
- `ginka account api-key` — Run a login on an OpenAI API key, which its own CLI keeps: Ginka's own agent (`ginka`), Codex and OpenCode. The key is asked for, or read from a pipe (`ginka account api-key <ID> [--replace]`)
- `ginka account refresh` — Ask the provider how much of a login's rate-limit windows is left (`ginka account refresh <ID>`)

## `ginka session`

Start and steer agent sessions

- `ginka session list` — List sessions, most recently active first
- `ginka session start` — Start an agent in a workspace (`ginka session start <WORKSPACE> <PROMPT>`)
- `ginka session wait` — Wait until the agent stops working, then print the last thing it said. Fails if it is still working after `--timeout` seconds (`ginka session wait <SESSION>`)
- `ginka session suggest` — Print what you might say next, as the session's agent sees it. Asks a cheap model once, and sends nothing (`ginka session suggest <SESSION>`)
- `ginka session send` — Send a follow-up. Queued if the agent is still working. With `--from <SESSION>` it is sent as that session, and the receiver is told who sent it and how to answer (`ginka session send <SESSION> <TEXT>`)
- `ginka session queue` — List follow-ups waiting behind the active turn (`ginka session queue <SESSION>`)
- `ginka session queue-edit` — Replace one queued follow-up without moving it (`ginka session queue-edit <SESSION> <ID> <TEXT>`)
- `ginka session queue-remove` — Remove one queued follow-up (`ginka session queue-remove <SESSION> <ID>`)
- `ginka session queue-move` — Move one queued follow-up to a zero-based position (`ginka session queue-move <SESSION> <ID> <INDEX>`)
- `ginka session queue-send-now` — Inject one queued follow-up into the active turn when supported (`ginka session queue-send-now <SESSION> <ID>`)
- `ginka session edit` — Edit a sent prompt, by the position `session log` shows it at, and run the conversation again from it in a new session (`ginka session edit <SESSION> <SEQ> <TEXT>`)
- `ginka session queue-add` — Queue a follow-up even where the running turn could take it now (`ginka session queue-add <SESSION> <TEXT>`)
- `ginka session queue-interrupt` — Stop the running turn and send this queued follow-up next (`ginka session queue-interrupt <SESSION> <ID>`)
- `ginka session queue-pause` — Hold the queue, or let it go with `--resume` (`ginka session queue-pause <SESSION>`)
- `ginka session queue-clear` — Throw away every queued follow-up (`ginka session queue-clear <SESSION>`)
- `ginka session compact` — Compact an idle provider conversation's context (`ginka session compact <SESSION>`)
- `ginka session respond` — Answer a question, plan or permission request in a running turn (`ginka session respond <SESSION> <REQUEST_ID> <RESPONSE>`). A card that asks several questions is answered one at a time with `--answer "Which database?=SQLite"` (repeat it for more questions or more picks), or set aside with `--skip`; the transcript lists each question with its numbered choices and their descriptions
- `ginka session options` — Replace provider options for later turns. Omitted options use the provider default (`ginka session options <SESSION>`)
- `ginka session access` — Change what a conversation's agent may do without asking, from its next turn on (`ginka session access <SESSION> <read-only|ask|auto|full>`). Refused for a conversation from a chat channel, whose binding sets the mode
- `ginka session cancel` — Stop an agent's process tree (`ginka session cancel <SESSION>`)
- `ginka session rename` — Rename a conversation (`ginka session rename <SESSION> <TITLE>`)
- `ginka session remove` — Forget a session, its transcript and its checkpoints (`ginka session remove <SESSION>`)
- `ginka session fork` — Take a copy of a conversation as it was, and carry on from there (`ginka session fork <SESSION>`). On the same agent from the end, the fork keeps the agent's memory and branches its thread on its first turn; from `--after` an earlier point, or onto `--agent` another, it starts fresh with the record. `ginka session send <SESSION> '/fork <message>'` does the same and sends the message to the branch
- `ginka session move` — Carry a conversation on, in place, in another workspace, of any project (`ginka session move <SESSION> <WORKSPACE>`). What the agent changed stays where it is; with its next prompt it is handed a digest of the transcript
- `ginka session switch` — Carry a conversation on, in place, on another login or agent (`ginka session switch <SESSION> --account <ID>`, `--agent`, `--model`). Between logins that share conversations the agent keeps its thread; otherwise it is handed a digest with its next prompt
- `ginka session resume` — Print the command that carries a session on in the agent's own CLI, or run it here with `--run` (`ginka session resume <SESSION>`)
- `ginka session sync` — Read what the agent's own CLI has added to a session's thread (`ginka session sync <SESSION>`). Sending a message, or opening the session in the window, does this too
- `ginka session cli` — List conversations an agent's own CLI started in a workspace's directory, which Ginka can adopt (`ginka session cli <WORKSPACE>`)
- `ginka session adopt` — Bring a conversation started in an agent's CLI into Ginka and carry on from it: the next turn resumes the same thread (`ginka session adopt <WORKSPACE> <AGENT> <ID>`)
- `ginka session search` — Find what was said, across conversations (`ginka session search <QUERY>`)
- A prompt cites another conversation as `@chat:#<id>`, of which the first eight characters do, and one message of it as `@chat:#<id>/<number>`; the agent is given a digest of it, or the message
- A prompt names a model as `@"model:<agent>/<model>"`, for work to hand over; the agent is told what `ginka_session_start` takes for it, and the conversation stays on its own model
- `ginka session log` — Print a session's transcript (`ginka session log <SESSION>`)

## `ginka tui`

Follow and answer conversations in this terminal

`ginka tui [SESSION]`

The session list, one conversation and a composer, for a terminal wide enough
or not; the most recent conversation opens unless one is named. What the agent
asks is answered by typing a choice's number or name, or in words; several
questions at once take one line each. The keys are on the last row. Leaving it
stops nothing. With `--host` it shows another machine's conversations.

## `ginka import`

Bring in the conversations the agents' own CLIs keep on this machine

`ginka import [PATH] [--all] [--days <DAYS>]`

Without a directory it lists every one `claude` or `codex` has been run in,
on any login. With one it imports what is there, registering the directory as
a project first when it is not one; `--all` does that for every directory
listed. `--days` is how far back to look (30; 0 is everything). A conversation
already in Ginka is skipped.

## `ginka attach`

Store a file the daemon keeps, and print the reference a message refers to it by

`ginka attach <PATH>`

## `ginka attachment-image`

Read a stored image by reference as a verified data URL. An unknown reference,
an unsupported format, or an image above the preview size limit prints nothing.

`ginka attachment-image <REFERENCE>`

## `ginka files`

List a workspace's files, best matches first

`ginka files <WORKSPACE> [QUERY]`

## `ginka fan-out`

Ask the same question in several worktrees at once

`ginka fan-out --agent <AGENTS> <PROJECT> <PREFIX> <PROMPT>`

## `ginka search`

Find lines in a workspace's files

`ginka search <WORKSPACE> <QUERY>`

## `ginka similar`

Find conversations and files that mean something like a query, in every project, whatever words they use: `ginka similar "why do we keep the lock short"`. Japanese and English both work, and each finds the other.

- `ginka similar <QUERY> [--project <PROJECT>] [--limit <LIMIT>]` — nearest first: conversations as `ginka session search` prints them, then files as `workspace:path:line: text`
- `ginka similar` — How far it has come: downloading, indexing, ready or failed

Off until `ginka settings set similar_search true`. The daemon then downloads a model of some 150 MB once ([ruri-v3-30m](https://huggingface.co/cl-nagoya/ruri-v3-30m), Apache-2.0) and reads every conversation and the committed or staged files of each project's own checkout, on up to half the cores; what changes later is read within minutes. Nothing is sent anywhere. It keeps its data in `~/.ginka/similar`, which can be deleted once the setting is off.

## `ginka show`

Print one of a workspace's files

`ginka show <WORKSPACE> <PATH>`

## `ginka open-editor`

Open an existing workspace file in an external editor on the daemon host.
`--line` is one-based. Set `GINKA_EDITOR`, `VISUAL`, or `EDITOR` to choose an
editor; otherwise Ginka looks for Zed, VS Code, or Cursor before the platform
default.

`ginka open-editor <WORKSPACE> <PATH> [--line <LINE>]`

## `ginka save`

Save an existing UTF-8 workspace file without overwriting a newer edit

`ginka save --expected-revision <EXPECTED_REVISION> <WORKSPACE> <PATH>`

## `ginka browser`

Each action takes a workspace ID first. The Ginka window asks for permission
per origin. Reads and DOM actions return numbered page elements on macOS and Windows.

- `ginka browser request-recording` — Ask the user to record the visible page on macOS
- `ginka browser stop-recording` — End capture for local review without sending any files
- `ginka browser tabs` — List tab numbers and mark the active one
- `ginka browser new-tab` — Open an HTTP or HTTPS address in a new tab
- `ginka browser switch-tab` — Activate a tab by number
- `ginka browser close-tab` — Close the active tab while keeping at least one open
- `ginka browser handoff` — Revoke access for workspace agents and return control to the user
- `ginka browser open` — Navigate the active tab to an address
- `ginka browser read` — Read the page that is open
- `ginka browser click` — Click something, by its number or a CSS selector
- `ginka browser type` — Put text in a field, or choose an option by its label. `--submit` presses Enter afterwards
- `ginka browser press` — Press a key, such as `Enter` or `Escape`
- `ginka browser scroll` — Scroll most of a screen (`--up` the other way), or to something
- `ginka browser wait` — Wait until the page shows some text
- `ginka browser evaluate` — Run a JavaScript expression in the page and print what it gives
- `ginka browser back` — Go back one page
- `ginka browser forward` — Go forward one page
- `ginka browser reload` — Load the page again
- `ginka browser resize` — Show the page at a width and height, or at the panel's own size when none is given

On macOS the embedded Chromium browser also supports these actions.
All pointer coordinates are viewport CSS pixels.

- `ginka browser screenshot` — Print a JPEG data URL and remember the visible page
- `ginka browser compare` — Print the remembered and current images on separate lines
- `ginka browser console` — Read recent console messages and exceptions
- `ginka browser network` — Read request outcomes without headers, query strings or bodies
- `ginka browser click-at` — Click at `x y`
- `ginka browser hover` — Move the pointer to `x y`
- `ginka browser drag` — Drag from `x y` to `to_x to_y`

## `ginka skills`

The skills the agents can load, and whether each is on

- `ginka skills list` — List every skill, grouped across the places it was installed. `--workspace <id>` lists what an agent there finds
- `ginka skills create` — Create a shared skill in the user root, or a registered project's root with `--project` (`ginka skills create <NAME> --description <TEXT> --body <MARKDOWN> [--project <PROJECT>]`)
- `ginka skills enable` — Turn every copy of a skill on (`ginka skills enable <NAME>`)
- `ginka skills disable` — Hide a skill from every agent by renaming its SKILL.md. Nothing is deleted (`ginka skills disable <NAME>`)
- `ginka skills install` — Install the skills that teach an agent to drive Ginka into Claude Code's and Codex's skills directories

## `ginka commands`

List the commands a workspace offers after `/`

`ginka commands <WORKSPACE>`

## `ginka slack`

The Slack connector: a bound channel starts an agent here, and the answer goes back to the thread (`docs/connectors.md`)

- `ginka slack status` — Whether the connector is configured, connected, and listening where
- `ginka slack bindings` — The channels the bot listens in, and where each one runs
- `ginka slack allow` — Let one more Slack member speak to the bot, by member id (`U…`) (`ginka slack allow <SENDER>`)
- `ginka slack test` — Post one message into a channel and take it back, to prove the tokens and the channel id are right (`ginka slack test <CHANNEL>`)

## `ginka usage`

Report what the work has cost

`ginka usage [--days 30] [--model <MODEL>]...`

`--model` counts only that model, as the last table names it; repeat it for several.

## `ginka changes`

Show what has changed in a workspace

`ginka changes <WORKSPACE>`

`--branch [BASE]` shows everything the branch did since it left `BASE` (the project's default branch when omitted): its commits and uncommitted work.

## `ginka history`

Show recent commits in a workspace, newest first

`ginka history <WORKSPACE>`

## `ginka review`

Leave comments on a diff and send them back to the agent

- `ginka review add` — Leave a comment on a file, and a line of it (`ginka review add <WORKSPACE> <PATH> <TEXT>`). `--line N --end-line M` covers a range of lines
- `ginka review list` — Every comment waiting, in reading order (`ginka review list <WORKSPACE>`)
- `ginka review remove` — Take one comment back (`ginka review remove <COMMENT>`)
- `ginka review send` — Send the batch to a session's agent as one message (`ginka review send <WORKSPACE> <SESSION>`)

## `ginka stage`

Put a file into the next commit, or take it back out

`ginka stage <WORKSPACE> <PATH>`

## `ginka stage-hunk`

Put one exact diff hunk into the next commit, or take it back out

`ginka stage-hunk <WORKSPACE> <PATH> <HEADER>`

## `ginka revert-hunk`

Throw away one exact unstaged diff hunk

`ginka revert-hunk <WORKSPACE> <PATH> <HEADER>`

## `ginka revert`

Throw away a file's uncommitted work

`ginka revert <WORKSPACE> <PATH>`

## `ginka image-diff`

Write a changed image as it was and as it is to `before.*` and `after.*` — uncommitted by default, `--staged`, or what one `--commit` did

`ginka image-diff <WORKSPACE> <PATH> [--staged] [--commit <ID>] [--out-dir <DIR>]`

## `ginka mcp-servers`

The MCP servers Ginka hands to every agent (`all`), and those Claude Code and Codex are configured with outside Ginka; `--workspace` adds that repository's `.mcp.json` and that project's own

`ginka mcp-servers [--workspace <WORKSPACE>]`

- `ginka mcp-servers add` — Add a server for every agent, or for one through the vendor's own CLI (`ginka mcp-servers add <all|claude|codex> <NAME> [--scope user|project|local] (--url <URL> [--key [--key-header <HEADER>]] | -- <COMMAND>...)`). `--key` asks for a key or reads it from standard input, and works with `all`; project and local scopes need `--workspace`. Environment variables are not passed: set those with the vendor's CLI, or in `settings.json` for `all`
- `ginka mcp-servers remove` — Remove one (`ginka mcp-servers remove <PROVIDER> <NAME> [--scope <SCOPE>]`)

## `ginka checks`

The checks on the workspace branch's pull request, read with `gh`; `--fix` hands the failing ones to the workspace's agent

`ginka checks <WORKSPACE> [--fix] [--agent <AGENT>]`

## `ginka link`

Print a `ginka://` link: to a conversation, or to a prompt that whoever opens it reads in the composer and sends themselves

`ginka link --session <SESSION> [--prompt <PROMPT>]`

`ginka link --prompt <PROMPT> [--workspace <WORKSPACE> | --project <PROJECT>] [--agent <AGENT>] [--model <MODEL>]`

- `--workspace` or `--project` names that repository in the link, by the address of its remote, so that it opens in the reader's own checkout
- By hand: `ginka://new?prompt=<text>`, percent-encoded and at most 8,000 characters, with `repo=owner/name` (GitHub, or an address), `pr=owner/name/123` (or the pull request's page), `agent=` and `model=`; and `ginka://session/<id>`

## `ginka prs`

Find a repository's pull requests by number, title, branch or author, read with `gh`. Without `--query`, the newest, open ones first

`ginka prs <WORKSPACE> [--query <QUERY>] [--limit <LIMIT>]`

`ginka prs --project <PROJECT> [--query <QUERY>] [--limit <LIMIT>]`

## `ginka watch-pr`

Send a conversation the news on the pull request open from a workspace's branch: checks that failed, all of them passing, reviews and comments by people who can push, and conflicts. Nothing is sent while the agent works. It ends when the pull request is merged or closed, the conversation is stopped or the workspace archived

`ginka watch-pr <WORKSPACE> [--off] [--session <SESSION>]`

## `ginka stack`

Build a change as a stack of branches, each reviewed against the one under it. `ginka changes --branch` and `ginka pr` go by that branch; the parent's own pull request is opened first

- `ginka stack new` — Create a worktree on a new branch cut from another workspace's (`ginka stack new <ON> <BRANCH>`). Uncommitted work does not come along
- `ginka stack set` — Say that a workspace's branch is stacked on another's. Changes no branch (`ginka stack set <WORKSPACE> <ON>`)
- `ginka stack unset` — Take a workspace out of its stack. Changes no branch (`ginka stack unset <WORKSPACE>`)
- `ginka stack restack` — Rebase every branch of a workspace's stack onto the one under it, past any whose pull request was merged (`ginka stack restack <WORKSPACE> [--push]`). Refused, with nothing changed, while an agent works in the stack or a branch that has to move has uncommitted work. A conflict stops it with that rebase open: finish it, by hand or with `ginka resolve`, and restack again. `--push` also pushes the branches `origin` has, replacing their history there unless it has commits this clone never had, and points their pull requests at the branches they are on now. The branch at the bottom is stacked on nothing and may be shared, so it is neither rebased nor pushed

## `ginka resolve`

Hand a stopped merge, rebase or cherry-pick's conflicts to an agent to resolve and finish

`ginka resolve <WORKSPACE>`

## `ginka commit`

Commit a workspace's work. `--fix-with-agent` hands a refusal — a failing hook, say — to the workspace's agent with what it said. `--amend` folds it into the last commit instead — keeping that commit's message when none is given — and is refused once the commit has been pushed.

`ginka commit <WORKSPACE> [MESSAGE]`

## `ginka push`

Push a workspace's branch, setting an upstream if it has none

`ginka push <WORKSPACE> [--force-with-lease]`

`--force-with-lease` pushes rewritten history (after an amend or a rebase), refused if the remote moved since the last fetch.

## `ginka pull`

Fetch and fast-forward a clean workspace branch from its upstream

`ginka pull <WORKSPACE>`

## `ginka sync`

Bring a workspace branch level with its remote: publish it if it was never pushed, otherwise fast-forward, then push what is ahead

`ginka sync <WORKSPACE>`

## `ginka pr`

Push a workspace's branch and open a pull request for it with `gh`, titled from its commits. Prints the pull request's address

`ginka pr <WORKSPACE>`

`--generate` has an agent write the title and description from the branch's commits and its diff against the default branch, instead of `gh --fill`; `--agent` picks which.

## `ginka notes`

Markdown notes, kept by the daemon

- `ginka notes list` — List notes, most recently touched first
- `ginka notes show` — Print one note's markdown (`ginka notes show <ID>`)
- `ginka notes add` — Write a new note. The body is read from stdin when `--body` is absent
- `ginka notes edit` — Replace a note's title and body. The body is read from stdin when `--body` is absent (`ginka notes edit <ID>`)
- `ginka notes remove` — Forget a note (`ginka notes remove <ID>`)

## `ginka tickets`

Tickets: work an agent handed over, to start in its own session

- `ginka tickets list` — List tickets, newest first: open ones unless `--all`
- `ginka tickets raise` — Raise a ticket. The prompt is read from stdin when `--prompt` is absent (`ginka tickets raise <WORKSPACE>`)
- `ginka tickets start` — Start an open ticket in a new session (`ginka tickets start <TICKET>`)
- `ginka tickets dismiss` — Decide against an open ticket (`ginka tickets dismiss <TICKET>`)

## `ginka quick`

Saved shell commands and prompts, run in a workspace

- `ginka quick list` — List a project's quick commands and the global ones
- `ginka quick add` — Save a shell command (`--shell`) or a prompt (`--prompt`) (`ginka quick add <NAME>`)
- `ginka quick remove` — Forget a quick command (`ginka quick remove <ID>`)
- `ginka quick run` — Run a shell quick command in a new terminal in the workspace (`ginka quick run <WORKSPACE> <ID>`)

## `ginka settings`

The daemon's settings: show them, or change one

- `ginka settings show` — Print the daemon's settings as JSON, environment and header values hidden
- `ginka settings providers` — List shipped providers, their enabled state and executable overrides
- `ginka settings provider` — Configure a provider for future turns (`ginka settings provider <PROVIDER> [--enable | --disable] [--program <PATH> | --clear-program]`)
- `ginka approval list` — What agents may always do without asking, by project (`ginka approval list [PROJECT]`)
- `ginka approval forget` — Take one back; the agent asks again next time (`ginka approval forget <ID>`)
- `ginka settings price` — Say what a model costs, in US dollars per million tokens, for the turns its vendor does not price (`ginka settings price <MODEL> --input 3 --output 15 [--cache-read 0.3] [--cache-write 3.75]`). `--as <MODEL>` counts it as another model instead; `--clear` forgets what was said
- `ginka settings favorite` — Mark a model as a favorite, which the window offers first whichever agent runs it (`ginka settings favorite <AGENT> <MODEL>`). `--remove` takes the mark away; `ginka agents --models` shows it
- `ginka settings model` — Add a model Claude, Codex or Gemini takes but does not list, to choose it like any other (`ginka settings model <AGENT> <MODEL>`). The other agents refuse what they do not list. `--remove` forgets it; `ginka agents --models` marks the ones added
- `ginka settings set` — Change one top-level setting. The value is JSON — `false`, `7`, `["codex"]` — and anything that is not is taken as a string (`ginka settings set <KEY> <VALUE>`)

## `ginka terminal`

The daemon's terminals in a workspace: open one, type into it, read what it printed, close it

- `ginka terminal list` — The terminals running in a workspace (`ginka terminal list <WORKSPACE>`)
- `ginka terminal open` — Open a shell in a workspace, and print its id (`ginka terminal open <WORKSPACE>`)
- `ginka terminal send` — Type a line into a terminal, and press Enter unless told not to (`ginka terminal send <TERMINAL> <TEXT>`)
- `ginka terminal read` — Print what a terminal has shown lately, as plain text (`ginka terminal read <TERMINAL>`)
- `ginka terminal close` — Close a terminal and stop its shell (`ginka terminal close <TERMINAL>`)

## `ginka cron`

Prompts and commands run on a cron schedule, on this machine's clock

- `ginka cron list` — List scheduled jobs, with when each fires next and how it last went
- `ginka cron add` — Schedule a shell command (`--shell`) or a prompt for an agent (`--prompt` with `--agent`). Use `--schedule <CRON>` for a recurring job or `--at <RFC3339>` for one firing with a time zone. `--precheck '<command>'` runs before a scheduled firing in the job's checkout; a non-zero exit skips it. `--prompt … --session <id>` sends the prompt into that existing conversation instead — a reminder, queued if it is busy
- `ginka cron remove` — Forget a scheduled job and its history (`ginka cron remove <ID>`)
- `ginka cron run` — Fire a job now, as its schedule would (`ginka cron run <ID>`)
- `ginka cron runs` — A job's firings, most recent first (`ginka cron runs <ID>`)

## `ginka mcp`

Serve Ginka's operations to an agent over MCP, on stdin and stdout

`ginka mcp`

## `ginka checkpoint`

Undo a completed turn or restore a workspace to a saved state

- `ginka checkpoint list` — List a workspace's checkpoints, newest first (`ginka checkpoint list <WORKSPACE>`)
- `ginka checkpoint undo` — Restore a completed turn's starting files and partial staging without moving HEAD (`ginka checkpoint undo <CHECKPOINT>`). Refuses later file/index edits, changed HEAD/branch and active agents in overlapping workspace roots. A recovery checkpoint is retained before mutation; older or unsupported checkpoints have ordinary restore only, including turns exposing pre-existing ignored files.
- `ginka checkpoint restore` — Put a workspace back to a checkpoint's state (`ginka checkpoint restore <CHECKPOINT>`)
