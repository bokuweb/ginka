# Changelog

Notable changes, newest first.

## Unreleased

### Conversation
- Settings → General → *Steps while an agent works* shows all of them, only
  those that failed, or only the answer. What is left out is one line that
  opens it.
- Formulas in answers, notes and previews are drawn: `$$…$$`, `\[…\]`, and
  `$…$` or `\(…\)` in a sentence. Prices and shell variables are left alone.
- A conversation can have a window of its own: *Open in its own window* in its
  ⋯ menu, or the palette. Choosing it in the main window brings that window
  forward, and closing it puts the conversation back.
- *Show only the conversation* in the palette closes every panel and brings
  them back.
- Fixed: a `ginka://` link could show another conversation of its workspace:
  when the one it names had just been started, or from Settings, Notes, the
  inbox or the board.
- Fixed: installing an agent from the registry could fail on Linux with "Text
  file busy" when something else was started at the same moment.

### Search
- *Search everywhere* (⌘⇧F) can also find conversations and files that mean the
  same in other words, in every project, in Japanese and English. Turn it on
  under Settings → Daemon or with `ginka settings set similar_search true`. It
  downloads a 150 MB model once and runs on this machine; nothing is sent
  anywhere. `ginka similar <query>` and the MCP tool `ginka_similar` search the
  same way.
- Fixed: turning to another conversation of the same workspace showed nothing
  when it was longer than 400 entries.

### Composer
- `/` opens a grouped menu as wide as the composer: working toward a goal,
  planning, reviewing and attaching files; your own commands; what can be done
  with the conversation; what the next turn runs with; what the window can
  show; the agent's own commands; and your skills. It opens before the first
  message too, and finds a row by its name or by what it does.
- New commands: `/review` reviews the uncommitted changes, or what you name,
  without changing anything; `/init` has the agent write `AGENTS.md`;
  `/compact` makes room in the agent's context. They work from the CLI and MCP
  as well.
- New commands the window carries out at once: `/attach`, `/new`, `/rename`,
  `/find`, `/undo`, `/resume`, `/model`, `/effort`, `/agent`, `/permissions`,
  `/diff`, `/files`, `/terminal`, `/browser`, `/usage`, `/skills`, `/search` and
  `/settings`.
- Command files in `.claude/commands` now work with every agent: one that does
  not read them, such as Codex, is told what the file says.
- The next prompt can be suggested: when a turn ends in the conversation you
  have open, the empty composer offers what you might say next. Tab or Right
  puts it in, Esc dismisses it, and nothing is sent by itself. Turn it on under
  Settings → Daemon or with `ginka settings set suggest_prompts true`; it is
  off by default because each one is a small request on your plan.
  `ginka session suggest <session>` asks for one.
- `#` in the composer finds a pull request by number, title, branch or author
  and puts its number in the prompt. `ginka prs` and the MCP tool
  `ginka_pull_requests` search the same way. Needs the GitHub CLI.
- `@` in the composer offers the models your agents run, and `@model:` only
  them. Naming one leaves the conversation on its own model; the agent is told
  how to start one there, for "have that one review it".
- `ginka://` links open a conversation, or a new one with a prompt, repository,
  agent and model filled in. Nothing is sent until you send it. Copy one from a
  row's menu, the palette or `ginka link`; agents have `ginka_link`.
- Fixed: a commit message or pull request text written by Codex, Ginka's own
  agent or any agent over ACP always failed.
- Asking an agent for a commit message no longer leaves a conversation behind
  in Claude Code's or Codex's own list, and runs on Haiku with Claude Code,
  which had been running it on Sonnet.

### Conversations
- `/btw` and `/side` are answered in a card over the conversation instead of
  replacing it on screen. Go on asking there, add the answer to your prompt, or
  open it whole, with a way back. They can be asked while the agent waits for
  your answer, too, and no longer take the workspace's place in the sidebar.
- A prompt the daemon refuses is put back in the composer with the reason.

### Agents
- Agents from the public ACP registry, such as Cursor, Cline, Goose, Junie and
  Kiro, can be installed, updated, signed in to and removed from Settings →
  *More agents* or with `ginka agents registry|install|login|remove`. They go
  into `~/.ginka/acp`, and Ginka has not tested them.
- The model picker also lists an installed agent whose models are not known yet.

### Pull requests and repositories
- A large change can go to review as a stack of pull requests. *New worktree on
  top…* in a row's menu, or `ginka stack new`, builds a branch on another one;
  its branch diff and its pull request are against that branch. *Restack* in
  the Git surface, or `ginka stack restack --push`, rebases the whole stack
  after a branch under it changed or was merged, and retargets the pull
  requests.
- A pull request can be watched: *Watch PR* in the Git surface,
  `ginka watch-pr <workspace>`, or an agent asking with `ginka_watch_pr`. When
  checks fail or all pass, someone who can push reviews or comments, or it
  comes to conflict, the conversation is sent a message and goes on working.
  It ends when the pull request is merged or closed, the conversation is
  stopped, or the workspace is archived.
- A project can have several folders. Pick them together in the add-project
  dialog, or later with *Folders…* in the project's menu or
  `ginka project folders`. Agents read and change all of them.
- A new worktree in such a project comes with a worktree of every Git
  repository in it, on a branch of the same name. The Git surface switches
  between them for changes, commits, pushes and pull requests, the Files
  surface for browsing, searching and editing, `@` in the composer offers the
  files of all of them, and undoing or
  rewinding a turn covers them all. The project's own checkout, and worktrees
  made before a folder was added, go on using the folder itself.
- A repository's setup commands, in `.ginka/config.json`, no longer run before
  you have seen them. A new worktree whose repository asks for some says so
  over the composer; allow them once and every later worktree is set up by
  itself, until the file changes. Commands that ran without asking before are
  asked about once.
- *Worktree setup…* in a project's menu edits that file: the commands to run
  and the untracked files to copy. `ginka project setup` shows it, and
  `--allow` allows it. A file that cannot be read is now reported there
  instead of only in the log.
- The add-project dialog is smaller and calmer, and needs no name: the folder's
  is used.
- A project can be cloned: paste a Git address, or `owner/name`, under *Clone*
  in the add-project dialog, or use `ginka project clone`.
- A project with no remote can be published as a private GitHub repository
  from the Git surface, or with `ginka project publish` (`--public`, `--name`).
- `ginka checks` no longer fails on a pull request that has no checks yet.
- `ginka project add .` adds the directory the command runs in, not the one
  the daemon was started from.

### Window
- Corners are tighter and come in three sizes only, by what a thing is.
- Creating a project asks for its name and then its source, with cloning a
  repository in a menu. All dialogs are laid out alike and close with a cross.
- Hints in empty fields are lighter than what you type.
- The macOS sidebar uses a more transparent native sidebar material.
- Drag the window from the top of any pane, including empty space in Notes.
  The sidebar footer now keeps Settings and the theme switch in one row.
  The composer still shows the agent and its usage.
- The terminal can be read in the light theme, which now gives it a light
  background.
- Keys typed quickly into the terminal arrive in the order they were typed.
- Terminal lines are no longer cut at the right edge or hidden below the bottom
  one, and the terminal dock opens at the height you left it. File paths are
  underlined when you point at them.
- The command palette is grouped under headings, has an icon on every row, and
  keeps the chosen row in view. Panel names follow the window's language.
- Changing the language also changes the hints in the fields already on screen.
- The Agents board lists only workspaces an agent has worked in.
- A window that opens on the Files or Skills tab lists what is there instead of
  saying there is nothing.
- The right panel has one header: tabs, the plus and the panel's controls share
  a row. The browser has one toolbar instead of two, with less used actions in
  a menu, and its tab shows the page's title.
- Opening a panel tab scrolls it into view, and the composer hides its usage and
  branch when there is nothing to show.

### Workspace browser
- On macOS, record and preview a browser bug. Add the silent clip, last frame,
  action log and Playwright test draft to a message for the agent. Check the
  action count and replay at full panel size before sending. Unchanged frames
  share storage while retaining their original timing.
- On macOS, choose Annotate to mark up a screenshot and attach the PNG to the current draft.
- Agents can switch tabs, work inside same-origin frames and open shadow roots,
  and hand control back to you. The window asks before granting access to each site.
- On macOS, each workspace starts with its own Chromium profile. Sign in again
  or import Chrome cookies into the workspaces that need them. Agents can compare
  screenshots, move the pointer, drag, and inspect console and HTTP activity.
  Update the window, CLI and daemon together for protocol 59.

### Terminals
- Reopening a workspace with a terminal area of another width no longer loses
  characters where a long command line had wrapped, and the shell is told the
  new width.

### Agents
- Choosing a file, command or skill in the composer leaves the caret after it
  instead of at the start.
- Ginka comes with an agent of its own, for an OpenAI API key and no other CLI.
  Enter the key on the home screen or with `ginka account api-key ginka`. It
  reads, edits and searches the worktree and runs commands, with the same
  permission questions as the rest. Ginka's own tools, the browser and your MCP
  servers work in it. It sees attached images and pictures in the
  worktree, and reads what you send while it works.
- What you send while Codex works goes into the running turn instead of waiting
  for the next one. It is read after the current step.
- An MCP server can be given to every agent at once, the built-in one included:
  in Settings → MCP servers, or with `ginka mcp-servers add all`. It is a
  command, or an address with a key if it wants one.
- `ginka settings show` no longer prints an MCP server's `headers` or a key in
  its address, and `settings.json` is written for you alone to read.
- A message sent to the built-in agent right after its turn ended could be
  refused with "another turn of this conversation is running"; and an MCP server
  was not always told that a call was cancelled.
- A message sent into a running turn no longer makes the turn look shorter than it
  was.
- Ginka's MCP tools that return an image return it as one, so Claude Code and
  Codex can look at it too.
- Codex no longer asks about every step: in *Ask for approval*,
  which was *Edit*, it works freely inside the
  worktree's sandbox and asks only to leave it. *Allow for this session* now
  holds for the whole conversation rather than one turn.
- A *Full access* mode (`--access full`) never asks and has no sandbox. What
  was called *Full* is now *Auto*, and keeps Codex in its sandbox.
- The access mode of a conversation can be changed while it goes on, from the
  composer or with `ginka session access`. It applies from the next turn, and
  not to conversations from Slack, whose channel sets it.
- With `agents.codex.transport = "exec"`, a follow-up in any mode but *Ask for
  approval* was refused by Codex.
- The access mode picked is kept for the next conversation and the next
  launch; full access is coloured while it is on.
- A permission that was given leaves the transcript, and the card asking for
  one is smaller and names files from the worktree.
- GitHub Copilot, Grok, Kimi Code and Qwen Code can be used, over the Agent
  Client Protocol.
- The model and reasoning effort of every ACP agent, Gemini CLI and OpenCode
  included, can be chosen like Claude's and Codex's: in the composer, with
  `--model`, or over MCP. The choice holds for that conversation and leaves
  the CLI's own settings alone. `ginka agents --models` prints what there is.
- A model Claude, Codex or Gemini takes but does not list can be added: type
  its name in the model picker's search, or `ginka settings model <agent>
  <model>`. Settings → Added models forgets it.
- `$name` in a prompt calls a skill, with a list to pick from in the composer.
  A skill installed for one agent works with every other. Skills that are
  links to a shared copy are found too.
- Models can be marked as favorites, across agents (the star in the model
  picker, or `ginka settings favorite`). The picker's search covers every
  agent, and its rows take the arrow keys and Return, as do those of `/` and
  `@`. A new conversation starts with the agent used last.
- A permission question from an ACP agent always shows the command, also when
  the agent titles it only *Bash*.
- An ACP agent that fails says why instead of *Internal error*, and one that
  is signed out says which command signs it in.

### Browser
- Agents can use a workspace's browser: open a page, read it, click, type,
  wait and run JavaScript, with `ginka browser …` or the `ginka_browser` tool.
  You are asked the first time and can take it back from the toolbar.
- A page can be shown at phone, tablet, laptop and desktop sizes, as far as
  the panel has room.
- The toolbar stops a page that is loading, and opens it in your own browser.

### Logins
- A second login shares conversations with the first, so a conversation can
  move between them without the agent losing its memory of it: pick another
  login in the composer, or `ginka session switch --account`. `--isolated`
  keeps a login apart, and `ginka account share` brings one in later. Logins
  added before this stay apart until then.
- `ginka account add --home` uses a directory that already holds a login.
- Claude's rate-limit windows show a percentage, asked of Claude Code itself.
- Codex and OpenCode can run on an OpenAI API key, entered in Settings → Logins
  or with `ginka account api-key`. Their own CLI keeps the key; Ginka does not.
- With no agent installed, the home screen offers the commands that install
  one.
- Settings has a Logins section: add, sign in, share conversations, remove.
- Codex's earned limit resets are counted, and one can be spent from Settings
  or with `ginka account reset`.

### With the agents' own CLIs
- `ginka import`, and *Import conversations from the CLIs* in the palette,
  bring in everything `claude` and `codex` keep on this machine, including
  what was started in a subdirectory, which goes on there, and the older
  conversations Codex has compressed.
- A conversation can be continued in the agent's own CLI, in a terminal tab
  or with a copied command (`ginka session resume`), and what is said there
  appears in Ginka.

### Conversations
- *Move conversation to…* in a row's menu and the palette, and `ginka session
  move`, carry a conversation on in another workspace or a new worktree, of
  any project. Changed files stay where they are; the agent is handed a digest
  that says so.
- `@` in the composer offers other conversations beside files, from any
  project; `@chat:` offers only them. The agent is given a digest of the one
  chosen. *Cite elsewhere* under a message copies a citation of that message
  alone, to paste into another conversation.
- `/clear` starts the agent afresh without leaving the conversation.
- `ginka session switch --agent` moves a conversation to another agent in
  place, with a digest of what was said.
- Codex conversations fork with the agent's memory intact, as Claude's do.
- What you do the moment a turn ends is no longer refused as "still working",
  and Stop between two turns says so once it has stopped.

### Organizing and writing
- A workspace can be snoozed from its row menu, the palette, `ginka workspace
  snooze` or MCP. A question, a failure or a message brings it back early.
- `⌘S` in the composer puts the prompt aside, and brings it back into an
  empty one, in any conversation. ↑ in an empty composer recalls sent prompts.
- A model's price can be set in Settings or with `ginka settings price`,
  which can also count one model as another.
- Reports can be narrowed to some models: tick them under *By model*, or use
  `ginka usage --model <model>`.
- Opening Git or Reports in the right panel fills it at once. It used to stay
  empty until the next refresh, up to fifteen seconds later. Empty checkboxes
  have a visible outline.
- `/goal` now keeps an agent working, turn after turn, until it says the goal is
  met or that it needs you, for at most twenty turns. `/goal pause`, or Stop,
  holds it and `/goal resume` goes on. A goal set before this waits for
  `/goal resume`.
- An approval card for a command, or for one of Ginka's own tools, offers
  *Always allow in this project*. It holds for exactly that command, that
  project and that agent (Claude or Codex). Settings → Always allowed and
  `ginka approval` list what was allowed and take it back.
- Workspaces can be archived by rule: after a number of idle days, or once
  their pull request is merged or closed and they have been quiet for an hour.
  Both are off until turned on in Settings → Daemon. A message brings such a
  workspace back.
- The folders of workspaces archived long enough can be removed by rule, off
  until turned on in Settings → Daemon. A folder goes only when nothing in it
  would be lost; the branch and conversations stay, and restoring the
  workspace makes it again. `ginka workspace cleanup` shows what would go.
- The model picker's rows keep their height in a long list.
- Pull requests are found for a project whose `origin` was added after the
  project was.
- The Archived section no longer ends in a *Show 25 more* that did nothing.

### Window
- Making the window shorter no longer pushes the foot of the composer out of
  it, and at the smallest window with both side panels open nothing runs off
  the right edge.
- Groups are drawn one way everywhere: a soft tray with a raised card in it,
  in the composer, transcript, home screen, agents board, settings and sidebar.
  Corners are rounder and follow one another.
- What waits, works or failed is a word on a tint of its own colour, and
  choices such as theme, on/off or diff layout are segmented controls.
- A finished turn's line shows which kinds of steps it took and how many
  failed. An opened step has a button that copies its output.
- The Tasks card has a progress bar, and the palette shows its shortcuts as
  keys.
- The Git surface leads with Sync, Push and Create PR, and keeps Pull, the pull
  request an agent writes and the list of turns in a menu. Writing a commit
  message starts from a field rather than a small button, and without a
  conversation the surface says so instead of reading forever.
- Settings has an index of its sections, which follows the page.
- The Skills surface opens on the skills: the form for a new one is behind *New
  skill*. Its filters, and those of Files, are segmented controls.
- The model picker no longer shows *Opus 5.6* twice: the one that stays on that
  version when Claude Code's own *Opus* moves on is marked *pinned*.
- An agent's steps are single lines instead of a card each, and a finished
  turn folds them into one (*Worked for 4m 48s · 9 steps*) above its answer.
- The end of a turn lists the files it changed, with *Review changes*, and its
  actions and details share one line.
- While an agent works, the transcript says for how long.
- Keyboard shortcuts work when nothing has the focus; before, none did until
  something was clicked into. Closing the palette returns to where you were,
  and it shows this platform's keys.
- The Git and Reports surfaces load as they are opened rather than on the next
  periodic refresh, up to fifteen seconds later.
- The last paragraph or list of an answer is formatted; before, it stayed raw
  Markdown after the turn had ended.
- Agents board cards, settings and tabs show a project's own name and the
  agent's logo, and only one sidebar row is lit at a time.
- One sidebar holds every project and its conversations, replacing the project
  rail and the separate session list. The selected project is set apart,
  projects close to a count, and the filter and search span all of them.
- A neutral palette: surfaces, rows and primary buttons have no hue, so colour
  means a status, a link, a project or an agent. Answers are set larger, in
  the primary text colour, on a near-solid ground.
- The home screen lists what needs you and what you left off, each row ending
  in what to do about it.
- Markdown tables are ruled rather than boxed, and links and inline code are
  readable on the dark theme.
- A conversation's history is read the moment it is opened, rather than on the
  next refresh with the home screen showing meanwhile.
- The home screen puts the composer at its centre, under the question and
  over four quiet starters, instead of leaving it at the foot of an empty
  column.
- Send lights up only when there is something to send, and the composer's
  option chips have no fill until pointed at, so one control stands out.
- Muted text, and the light theme's status colours, now meet WCAG AA on
  every surface; a test holds them there.

### Agents and sessions
- A Codex file change is named by the files it touched and no longer reads as
  still running after it is done.

### Packaging
- The macOS development app no longer marks local build outputs as downloads.
  This prevents repeated Gatekeeper prompts when agents run Rust build scripts.
- The logo sits small and dim beside the name at the top of the sidebar.
- Ginka has a logo and an app icon: six prompt chevrons set as a silver
  flower. The macOS bundle and the Linux desktop entry both carry it.

### Speed
- Checkpoints no longer read the whole repository at every turn, and nothing
  waits on one being taken.
- Long conversations draw faster, and fork faster.
- An agent's text keeps streaming while the workspace list is read again, and
  the list is read faster with many workspaces.

## 0.2.0 — 2026-10-05

### Agents and sessions
- Fork a conversation on the same agent, as Claude Code does: a turn's
  *Fork* menu offers *Fork here on <agent>* first, and `/fork [message]`
  forks the whole conversation from the composer, the CLI, MCP or Slack,
  sending the message to the new branch only.
- A fork from the end keeps the agent's memory and gets a thread of its own
  on its first turn (Claude's `--fork-session`); before, the original and
  the fork wrote into one Claude session.
- A fork from an earlier turn starts a fresh thread with the record up to
  that turn; before, the agent still remembered what came after it.

### Packaging
- The macOS release builds install both architectures for the pinned Rust
  toolchain, sign Chromium's bundled libraries before notarizing, and print
  Apple's log when notarization is refused.

## 0.1.0 — 2026-10-04

The first release.

### Agents and sessions
- A background daemon owns agents, terminals, git and state; the window, the
  `ginka` CLI, an MCP bridge and a Slack connector all speak one protocol to
  it. One daemon per state directory; a newer build replaces an older one.
- Drivers for Claude Code and Codex, and Gemini CLI and OpenCode over the
  Agent Client Protocol; streaming answers, steering, a stored follow-up
  queue that survives stops and restarts, and permission questions.
- Several logins per provider, with each login's rate-limit headroom.
- Checkpoints at every turn, rewind, fork onto another agent, second opinion,
  edit-and-resend.
- Fan-out: one prompt in a worktree per attempt, compared side by side, the
  winner kept and merged.
- Scheduled prompts and commands on cron, with overlap-skip, history and a
  precheck that skips a firing its probe says is pointless.
- A turn refused by a usage limit holds its queue and resumes by itself once
  the window resets.
- Agents write a line of status on their workspace, shown in the sidebar.
- A merge or rebase stopped on conflicts is handed to the agent in one step.
- An Agents board: every agent across projects, by what it needs from you.
- The account picker names each login's email, organisation and plan.
- A second opinion from another model of the same provider when it is the
  only one signed in.
- Diff a branch against its base; force-push with a lease; hand a commit a
  hook refused to the agent.
- Copy a terminal's context, scrollback included, and OSC 52 clipboard
  writes from programs in it.
- `/plan` for one read-only planning turn; agent-written pull request
  titles and descriptions; a suggested login with more room; a *new* mark
  on conversations that finished out of sight.
- Review comments over a range of lines; reminders sent into an existing
  conversation.
- A pull request's checks, and the failing ones handed to the agent; editor
  autosave that never writes over a file an agent changed.
- Mute a project's notifications for a few hours or until turned back on.
- See the MCP servers Claude Code and Codex are configured with.
- Step to the next or previous conversation, close all tabs, and copy a
  conversation's id from its row.
- Rebind or free keyboard shortcuts in `keymap.json`.
- See a changed image as it was beside as it is.
- Lines an agent wrote are marked in the diff until someone edits them.
- Preview tabs: a single click in the file tree reuses one tab.
- Add and remove Claude Code's and Codex's MCP servers through their own
  CLIs.
- Check, on request, whether a newer agent CLI is out.
- `.worktreeshare` links heavy ignored directories (`node_modules`) into each
  new worktree instead of copying them.
- Usage and cost, priced from the public rate table where a vendor does not.
- An agent's questions are answered in a form above the composer: each
  question's choices with their descriptions, several picks where allowed,
  an answer of one's own, and skip — by number key or click
  (`ginka session respond --answer`, `--skip`).

### The window
- Project rail, virtualized session list and transcript, tabs, the home
  screen with first-run steps, and the window reopening where it was left.
- Review: unified and split diffs, staging by file and hunk, commits and
  amending an unpushed one, pull
  requests through `gh`, a history graph, and line comments sent back to
  the agent.
- Terminals owned by the daemon, with splits, scrollback search and file
  links; a files surface with an editor and language servers; a browser
  surface with element inspection.
- Inbox (the e1 GitHub client, `--features github`), notes, skills, quick
  commands, and settings; English and Japanese.
- Desktop notifications with sounds, and a Dock badge.

### Reach
- Reports count agents run outside Ginka, from Claude Code's and Codex's own
  logs, by model and by project.
- Skills that teach an agent to drive Ginka (`ginka skills install`), and
  `ginka terminal` for the daemon's terminals.
- The browser's address bar completes from history.
- A Linux archive with an install script.

### Robustness
- Crash reports written to the logs directory, and the daemon's settings
  read again when edited by hand.
- Pushes, commits, searches, diffs and the workspace list wait on git and
  the network without holding up every other window and command.
- Stopping the daemon stops the agents and terminals it started; a request
  that fails inside the daemon is answered with an error instead of
  dropping the connection.
- `ginka doctor` says which git, gh and agent CLIs it can run.

### Also in this repository
- `aws`, a standalone desktop client for Amazon SQS on the same toolkit:
  queues, messages, and sign-in through the AWS Console, IAM Identity
  Center or an existing profile.
