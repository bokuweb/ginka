# Using Ginka

Ginka runs coding agents — Claude Code, Codex, Gemini CLI, OpenCode, GitHub
Copilot, Grok, Kimi Code, Qwen Code, and one of its own — each in a git
worktree of its own, and keeps what they do in one place: the
conversation, the diff, the terminals, and what it cost. A background daemon
owns all of it, so agents keep working when the window closes; the window,
the `ginka` command and agents themselves (over MCP) are all clients of it.

This guide walks through a first session. [`cli.md`](cli.md) lists every
command.

## Install

- **macOS:** open `Ginka-<version>.dmg` and drag Ginka to Applications. The
  command line is inside the app; to put it on your `PATH`:

  ```bash
  ln -s /Applications/Ginka.app/Contents/MacOS/ginka /usr/local/bin/ginka
  ```

- **Linux:** unpack `ginka-<version>-linux-<arch>.tar.gz` and run
  `./install.sh`, which installs into `~/.local` (`PREFIX=` to choose) and
  adds a desktop entry. `./install.sh uninstall` removes it again.

- **From source:** `cargo run` starts the window; the command line is
  `cargo run -p ginka-cli --`. The browser surface needs the window run as
  an app: `scripts/dev-macos` builds one with Chromium inside (the first
  build downloads Chromium to `~/.local/share/cef`, about 500MB, and needs
  `cmake` and `ninja`).

Ginka runs the agent CLIs you already have and are signed in to; it never
signs in for you. `ginka agents` says which ones it found.

## First run

The home screen says what is left before the first prompt: an agent that
can run, and a project to run it in. **Add project…** registers a
repository or a plain folder. Then type what you want done and press Enter.

The conversation runs in a worktree on a branch of its own, so the agent's
changes stay apart from yours. The sidebar lists every workspace; a row says
whether its agent is working, waiting for you, or done, shows the line of
status the agent last wrote — or you did, from the row's *Status note…* — and says *new* when it finished while you were
elsewhere. **Agents** in the rail is a board of every agent across projects,
by what it needs from you. ⌥⌘↓ / ⌥⌘↑ step through the list.

## While an agent works

- **Follow up** by typing again. If the agent is mid-turn, the message is
  steered into the turn where the agent allows it, and queued otherwise; the
  queue is above the composer, where it can be edited, reordered, held or
  sent now.
- **Answer** a question, plan or permission request from its card.
- **Stop** with the stop button that replaces send while the agent works.
- **Access mode** (the chip in the composer) says what the agent may do
  without asking: read only, ask, or auto. `/plan …` runs one turn read-only
  to get a plan; the next turn runs as before.
- **Usage limits.** A turn a usage limit refused holds the queue and resumes
  by itself once the window resets; the queue says when. Near a limit, the
  account chip names a login with more room.
- **Have the next prompt suggested.** With *Suggest the next prompt* on in
  Settings → Daemon, the empty composer offers what you might say next when a
  turn ends. Tab puts it in to edit or send, Esc dismisses it. Each one is a
  small request to a cheap model on your plan, so it is off until you turn it
  on, and only the conversation you have open asks.
- **Put a prompt aside** with ⌘S (Ctrl+S on Linux); the same keys in an empty
  composer bring the last one back, in any conversation. ↑ and ↓ in an empty
  composer go through the prompts you sent in this one.
- **Set a goal** with `/goal <what you want>`: the agent goes on, turn after
  turn, until it says the goal is met or asks for you, for at most twenty turns.
  Stop or `/goal pause` holds it, `/goal resume` goes on, `/goal done` forgets it.
- **Ask aside** with `/btw <question>`: it is answered in a card over the
  conversation, read-only, while the agent goes on with its work. `/side` does
  the same with the conversation's own access mode, and may wait for the
  question. *Add to chat* cites the answer in your prompt, *Open* makes it the
  conversation on screen, and a closed one is under *Conversations*.
- **Allow a command for good** with *Always allow in this project* on its card.
  Only the very same command goes ahead unasked, in that project, for that
  agent, and never in a read-only turn. Take it back in Settings → Always
  allowed.
- **Call a skill** with `$` and its name, anywhere in a prompt: `$ship to
  staging`. The list that opens takes ↑, ↓ and Return. It works with every
  agent, whichever one the skill was installed for.
- **Name a pull request** with `#` and its number, or a word of its title,
  branch or author: `compare this with #cart`. The list needs the GitHub CLI,
  signed in. The agent gets `#12`, and reads the rest with `gh` itself.
- **Share a prompt or a conversation as a link**: *Copy link* in a row's menu,
  or *Copy the prompt as a link* in the palette. A `ginka://` link opens Ginka
  with the prompt in the composer; it never sends it, and never replaces what
  you were writing. A link to a conversation works on the machine that has it,
  and cites it when pasted into a prompt. Many sites, GitHub among them, do not
  make `ginka://` links clickable: paste those into the browser's address bar.
  `ginka link` writes them too (`docs/cli.md`).
- **Keep the models you use at hand**: the star beside a model in the picker
  puts it in the favorites, which hold every agent's. Searching there looks
  through every agent's models too.
- **Use a model that is not listed**, such as a preview, with Claude, Codex or
  Gemini: type its full name in the model picker's search and choose *Add*.
  Whether your login may run it is for the agent to say. Forget it in
  Settings → Added models. The other agents run only what they list; a model
  added in their own configuration appears by itself after the next turn.
- **Archive by rule** in Settings → Daemon, or with `ginka settings set
  archive_idle_days 7` and `archive_closed_pull_requests true`. Only the list
  changes: files and conversations stay, and a message brings a workspace back.
  Pinned, snoozed and scheduled ones, those with an agent at work, and a
  project's own checkout are left alone.
- **Remove the folders of archived workspaces** in Settings → Daemon, or with
  `ginka settings set cleanup_archived_days 30`. It is off until you turn it
  on, and takes only worktrees Ginka made. A folder stays while it holds
  uncommitted changes, an ignored file that is nowhere else (a `.env` unlike
  the project's own, say; `node_modules`, `target` and the like do not count),
  or commits that are neither pushed nor merged. So does one that is pinned,
  snoozed, scheduled, locked, or has an agent or a terminal in it. The branch
  and the conversations stay; restoring the workspace, or sending it a
  message, makes the folder again. `ginka workspace cleanup` shows what would
  go and why the rest stays.
- **Snooze** a workspace from its row menu to clear it from the list for a
  while. Its agent goes on working, and it comes back early if the agent asks
  something or fails, or when you send it a message.

## Reviewing the work

The right panel's **Changes** surface shows what changed — unstaged and
staged, unified or side by side. Stage or throw away a file or a single
hunk, click a line to comment on it, and **Send to the agent** returns every
comment to the agent as one message — shift-click a second line to comment
on a range. Commit, amend an unpushed commit, push and open a pull request
from the commit box (`gh` must be signed in for pull requests); *Create PR,
written by the agent* has an agent write its title and description. A ✦
beside an added line means an agent's turn wrote it and nobody has edited it
since. A changed image can be shown as it was beside as it is.

When something stops the work, the agent can be asked to sort it out:
*Ask the agent to fix it* after a commit hook refuses, *Fix failing checks*
while the pull request's checks are red (*Checks* lists them, failures first), and *Resolve conflicts with the
agent* on a row stopped mid-merge. After an amend or rebase of pushed work,
a refused push offers *Force push…* with a lease.

Every finished turn is a checkpoint: **Rewind** puts the worktree back to
how it was, and a turn's footer offers **Fork** — on the same agent, as
Claude Code's fork does, or onto another — and **Second opinion** from one.
`/fork` in the composer forks the whole conversation, and `/fork <message>`
sends the message to the new branch; the original hears none of it. `/clear`
keeps the conversation but starts the agent afresh, with no memory of it.

## Several attempts at once

**Try several ways** in the composer asks the same prompt in a worktree per
attempt — several agents, several times each. **Compare** sets the attempts
side by side; **Keep** archives the others, and **Merge** merges the winner
into the branch your project is on first.

## Terminals, files and the browser

- The terminal dock at the bottom belongs to the daemon: builds keep running
  when the window closes. Quick commands (▶) run saved commands in it.
- The **Files** surface searches and edits the worktree, with language
  servers where they are installed. A single click previews a file in a
  reusable tab; a double click or an edit keeps it. Buffers save themselves a
  second after you stop typing, but never over a file an agent changed.
- **Search everywhere** with ⌘⇧F (Ctrl+Shift+F on Linux): what was said in any
  conversation, and the project's files. Turn on *Search by meaning* in
  Settings → Daemon and it also finds, in every project, conversations and
  files that mean the same in other words, in Japanese or English. That
  downloads a 150 MB model once and then reads everything on this machine,
  which takes the CPU a few minutes; nothing is sent anywhere.
- *Copy terminal context* in the palette copies the terminal's last lines,
  scrollback included; a program's own copy (OSC 52, as in vim or tmux)
  reaches the clipboard.
- The **Browser** surface has up to eight tabs per workspace, with history
  completion and find in page; **Inspect** sends a page element to the
  composer. The **…** menu holds find, a new tab and the page at a phone's or a
  tablet's size.
- On macOS, select **… → Record**, then **Start**, to demonstrate a browser bug. Use test
  data. The silent video includes everything visible in the page, including
  private information. Stop within 60 seconds. Capture also ends on tab or
  origin changes, hiding the browser, a frame size change or 20 MiB of JPEGs.
  Check the action count after stopping. **Preview** plays the clip over
  the visible page. Still frames hold their original duration without
  storing duplicate images. **Discard** drops the in-memory copy.
  **Add to draft** attaches a MOV, the last frame, a timestamped JSON log and
  a Playwright test draft. Describe the expected result before sending.
  The agent can use the log and JPEG even without video support.
  The log records top-level clicks, drags, edits, selections, some keys,
  scrolling, navigations, console severity and HTTP routes/status. Paths
  and element IDs may identify data. Input values, URL queries and fragments,
  headers, request bodies and console text are omitted from the log.
  Review the generated selectors, redirects, iframe interactions and setup.
  Set `GINKA_REPRO_URL` to the full local test page, provide synthetic
  `GINKA_INPUT_1` etc. and set `GINKA_EXPECT_TEXT` to the expected visible
  text or replace the assertion. The draft restricts requests to the local
  test origin. Review any additional origins before allowing them. Run in
  the project's Playwright suite.
- On macOS, select the pen in the browser's toolbar to capture the visible page.
  Draw or add text, then choose **Attach annotation** to put one PNG in the
  draft. Describe the change you want and send when ready. Cancel discards
  the capture. Check for private information before sending the screenshot.
  This action does not grant an agent access to your browser.
- Agents can use that browser too, so *check it in the browser* works: you
  watch them open, click and type. Approve the displayed origin only if you
  trust the agents in that workspace to act with your sign-ins. A different
  port or scheme needs a separate approval. The robot button revokes all grants
  for that workspace in the current window. Agents can also hand control back.
- On macOS, tabs in one workspace share a Chromium profile. Other workspaces
  have separate cookies and site storage. The old shared profile stays on disk.
  Importing Chrome cookies applies only to this workspace. An approved agent can
  see screenshots, JavaScript console output and the paths and outcomes of HTTP
  requests. Console messages and paths can contain sensitive information.
- Try asking an agent to open a local app, reproduce a layout issue, take a
  screenshot, fix it and compare the same view after reloading. The browser
  returns both images to an MCP client that supports images. See the
  [browser skill](../skills/ginka-browser/SKILL.md) for the CLI equivalents.

## On a schedule

**Settings → Scheduled** (or `ginka cron`) runs a prompt or a command on a
cron schedule, in a workspace or the project's own checkout. A run is
skipped while the previous one is still going, or when its precheck — a
shell command — exits non-zero. `--session` makes a prompt a reminder in an
existing conversation instead of a new one. *History* on a job (or
`ginka cron runs`) shows how its latest firings went.

## What it cost

**Reports** shows tokens and cost by day, agent, login, model and project —
including agents you ran in a terminal outside Ginka, read from their own
session logs. A cost marked ≈ is estimated from the public rate table
rather than reported by the vendor. Tick models under *By model* to count only
those, or use `ginka usage --model <model>`.

## Several logins

A provider can have more than one login (*Add a login…* in the agent picker,
or `ginka account add`). The composer's account chip picks which one is used,
by new conversations and by the one on screen: an idle conversation carries on
where it was on the login you choose. Ginka never switches by itself. The
usage chip shows the tightest rate-limit window.

Logins of one provider share their conversations, including the ones you
started in a terminal, while each keeps its own sign-in. Clear the checkbox
when adding one (or pass `--isolated`) to keep its conversations apart. If you
already have a second login in a directory of its own, such as
`~/.claude_personal`, name it and it is used as it is.

**Settings → Logins** lists them all, to add, sign in, share or remove one.
Removing a login keeps its folder. Where Codex has given you resets to spend,
the count is there, and *Spend a reset* opens the limits early; it asks first,
because it cannot be undone.

### An OpenAI API key

With no agent installed, the key is all there is to set up: press *Use an
OpenAI API key…* on the home screen, or *Use API key* beside **Ginka** in
**Settings → Logins**, or run

```bash
ginka account api-key ginka
```

That signs in the agent Ginka comes with. It reads, searches and edits files in
the worktree and runs commands, and continues its conversations like any other.
It asks before a command, and before an edit too when the chat is read-only;
*Auto* asks about nothing. It reads the project's `AGENTS.md` or `CLAUDE.md`.
It has Ginka's own tools, the workspace browser among them, and the MCP servers
in `settings.json` → `tools.servers`. A tool whose server says that it only
reads is used without asking; any other is asked about like a command, and one
of Ginka's can be allowed for good. The browser asks in its own toolbar
instead. Images you attach, marked-up ones included, are shown to the model,
and it can look at pictures in the worktree. What you send while it works is
read after the step it is on. The key is in the macOS keychain, or on Linux in
`~/.ginka/agent/openai-key`, which only you can read. That keeps it from other
users, not from a program you run yourself, and a command you let an agent run
is one.

Codex and OpenCode run on a key too, once they are installed:

```bash
ginka account api-key codex
```

The CLI keeps the key with its own sign-ins, and uses it in a terminal too.
Ginka passes it on and stores no copy. To have a ChatGPT sign-in and a key side
by side, add a second Codex login and give that one the key: on a login that is
signed in, the key takes the place of the sign-in, which is asked about first.
OpenAI checks the key with the first message and bills its use to your API
account.

### Other agents

Settings → *More agents* lists the public
[ACP registry](https://agentclientprotocol.com/registry): Cursor, Cline, Goose,
Junie, Kiro and others. *Install* downloads one from its maker into
`~/.ginka/acp`, starts it once to see that it answers, and from then on it is in
the model picker like the rest. *Sign in* runs the agent's own sign-in in the
workspace's terminal. On the command line:

```bash
ginka agents registry
```

```bash
ginka agents install goose
```

Ginka has not tested these agents, and one runs with your permissions like any
program you install. It asks before acting only if it raises permission
requests itself. Nothing updates on its own: *Update* appears in the list when
another release is out. Your agents can use an installed one, but cannot
install any.

## With `claude` and `codex` in a terminal

- *Import conversations from the CLIs* in the palette, or `ginka import`,
  lists every folder they have been run in and brings the conversations in.
  One started in a subdirectory of a repository comes in with the repository,
  and the agent goes on working in that subdirectory.
- *Continue this conversation in the agent's own CLI* opens it in a terminal
  tab; *Copy the command…* gives you the command for a terminal of your own.
  What you say there is in Ginka's transcript when you come back.
- While the conversation is open in Ginka's terminal tab, send from there:
  the composer's messages are refused until it closes.

## Letting agents drive Ginka

`ginka skills install` gives Claude Code and Codex skills for starting other
agents, following a session, using a terminal or the browser and running a review loop —
all through the `ginka` command. Agents Ginka starts are also given Ginka's
MCP server.

**Settings → MCP servers** lists the servers your agents have, and adds or
removes them. One for *every agent* is handed to each agent Ginka starts from
then on, the built-in one included. One for Claude Code or Codex goes into that
CLI's own configuration, through the CLI. From a terminal:

```bash
ginka mcp-servers add all docs -- npx -y docs-mcp
```

```bash
ginka mcp-servers add all tickets --url https://tickets.example/mcp --key
```

`--key` asks for the key and sends it as a bearer token; `--key-header
X-Api-Key` sends it in another header. Do not put a key in the address: an
address is on the command line of Claude Code and Codex, where other users of
the machine can see it, and a header is not. The servers for every agent are in
`settings.json` in `~/.ginka`, keys included, and only you can read that file.
A program you run yourself can too, a command you let an agent run among them.
Environment variables for a server that is started are set there:

```json
{
  "tools": {
    "servers": {
      "docs": { "command": "npx", "args": ["-y", "docs-mcp"], "env": { "DOCS_ROOT": "/srv/docs" } }
    }
  }
}
```

With Claude Code and Codex, those variables are on the command line, so a key is
better kept in the server's own configuration.

An address is that of a server over streamable HTTP. Servers that want you to
sign in through a browser do not work for every agent; add those to the agent's
own configuration. Agents other than Claude Code, Codex and the built-in one are
given a server with an address if they say that they take one.

*Check for updates* asks npm whether a newer agent CLI
is out and shows the command that updates it — nothing is installed for you.

## Making it yours

- Settings → General → *Steps while an agent works* shows every step, only
  the failed ones, or nothing but the answer. The palette has the same three,
  and *Show only the conversation*, which puts every panel away until you ask
  again.
- *Open in its own window*, in a conversation's ⋯ menu or the palette, takes
  it out of the main window. Its panels, terminals and draft go with it, and
  the list marks it with an arrow. Close the window, or press the button in its
  header, to put it back. Closing the main window closes them all, and they are
  not reopened with Ginka.
- Formulas in answers are drawn. Write `\$` for a dollar sign that is taken
  for one, or turn *Formulas* off in the same place.
- A project's ⋯ menu mutes its notifications for a few hours, or until you
  turn them back on.
- Settings → Themes picks a theme for dark and one for light. *Import…* takes a
  VS Code color theme (the `.json` in an extension's `themes` folder) and moves
  text that would be hard to read until it is not. *Copy the current one to
  edit* writes the theme on screen to a file and opens it. The palette lists
  every theme as *Theme: …*.
- A theme is a file in `themes/` beside `app.json`, and says only what it
  changes: `{"name": "Harbour", "appearance": "dark", "colors":
  {"bg.window": "#101820", "accent": "#7FD1C7"}, "syntax": {"keyword":
  "#C39BD3"}}`. The colours are those of `assets/themes/dark.json`. What you, or
  an agent, save in the file of the theme on screen shows within seconds; a
  mistake puts the built-in theme back and says what is wrong.
- `keymap.json` beside `app.json` rebinds or frees shortcuts:
  `[{"keys": "cmd-shift-b", "action": "toggle_sidebar"}, {"keys": "cmd-b", "action": null}]`.
  The action names are in `ginka_ui::keymap::ACTIONS`.
- `.worktreeinclude` lists ignored files (`.env`) copied into each new
  worktree; `.worktreeshare` lists heavy ignored directories (`node_modules`)
  linked into each instead of copied.

## On another machine

With Ginka on a second computer you can log in to over ssh, link it:

```bash
ginka host add gaming-pc me@192.168.1.20
```

**Settings → Machines** opens a window on it, where the projects, agents and
terminals are that machine's. Agents here are told about it too, so asking for
something that needs its GPU lets them start an agent there and bring the
result back by way of git. `ginka --host gaming-pc …` runs any command there.
[`hosts.md`](hosts.md) has the details, including how to keep a machine from
agents.

## Where things are

State lives in `~/.ginka` (`GINKA_HOME` to move it): the database, the
daemon's settings (`settings.json`, also `ginka settings show|set`), logs,
and crash reports. `ginka doctor` reports on it.
