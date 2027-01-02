# T3 Code capability map

What [T3 Code](https://github.com/pingdotgg/t3code) can do, and where Ginka
stands on each. Read from its user guide and source at commit
[`91ad8c5`](https://github.com/pingdotgg/t3code/commit/91ad8c5cad601bd2c939a5fb12ef13acc22c1b24)
(2027-01-01). Like [`monocode-parity.md`](monocode-parity.md) this is an
inventory of behaviour, not an implementation source: what Ginka has is
written here, on its own architecture.

- **Done** — a usable path exists, even where the shape differs.
- **Partial** — part of it exists; the gap is named.
- **Missing** — nothing yet, and nothing in the roadmap says no.
- **Out** — against a stated non-goal (`docs/roadmap.md` §3.2, §7). Having it
  means changing that decision first.

*New* marks what landed with this document.

## Logins and the vendors' CLIs

| T3 Code | Ginka |
| --- | --- |
| Several logins per provider, each with its own directory | **Done.** |
| Point a login at an existing directory (`~/.claude_personal`) | **Done**, *new*: `account add --home`, and the dialog's folder field. |
| Logins that share conversations; a thread switches login and resumes | **Done**, *new*, and the default. A second login needs no links made by hand (`docs/accounts.md` §4.1). |
| A wholly separate login | **Done**, *new*: `--isolated`; `account share` undoes it. |
| Environment variables per login, for gateways and routers | **Done** in `settings.json`; no editor in Settings. |
| Switch provider mid-thread with a digest | **Done**, *new* in place (`session switch --agent`, MCP); the window offers it as a fork. |
| Import Claude Code and Codex conversations, per project or all | **Done**, *new*: `ginka import` and a dialog, over every login. Pi is not a Ginka provider. |
| — | *New*, beyond it: a session continued in the vendor's CLI, and what is said there read back. |
| Sign in from the app, with a pasted code on a remote host | **Done** as the vendor's own sign-in in a terminal. |
| Run Codex on an OpenAI API key, entered in the app | **Done**, *new*, for OpenCode too: *Use API key*, `ginka account api-key`. With neither installed, the built-in agent runs on the key itself. |
| Subscription windows per login, with percentages | **Done**; Claude's percentage is *new*. |
| See and spend banked reset credits | **Done** for Codex, *new*: `account reset`, and Settings. |
| CLIProxyAPI hub and HTTP quota sources | **Missing.** |
| Manage logins in Settings | **Done**, *new*: add, sign in, share, remove. |
| Resume at reset after a usage limit | **Done.** |

A conversation started in a subdirectory comes in with its repository and is
carried on in that subdirectory; rollouts Codex has compressed are read too.
Known limit: a conversation whose directory no longer exists is not listed.

## Providers

| T3 Code | Ginka |
| --- | --- |
| Claude Code, Codex, OpenCode, Grok Build, GitHub Copilot | **Done.** Gemini CLI, Kimi Code and Qwen Code too. Each runs on the model and reasoning level chosen in Ginka. |
| Cursor, Antigravity, Kiro, Pi, Muse Code, fx | **Partial.** From the ACP registry, untested, *new*; fx is not in it. |
| Any agent from the ACP registry | **Done**, *new*. Settings → More agents, or `ginka agents install`. |
| Custom models; provider enable/disable; command override | **Done.** Models are added, for Claude, Codex and Gemini, from the picker's search or with `settings model`, *new*. |
| Favorite models, search across providers, the last choice kept | **Done**, *new*. |
| Newer-CLI checks | **Done.** |

## Conversations

| T3 Code | Ginka |
| --- | --- |
| `$` for a skill, anywhere in a prompt | **Done**, *new*, and for every agent: one that does not find the skill itself is sent its instructions. |
| Queue or steer, edit, remove, send now, resume after a restart | **Done.** |
| `/compact`, `/fork`, `/goal`, side chats (`/side`, `/btw`) | **Done**; compaction is Codex only. `/goal` keeps working until it is met, with pause and resume, *new*. A side chat opens in a card over its conversation and can be added to the prompt, *new*; there is no *Ask in side chat* on selected text, and archiving is per workspace. |
| `/clear` | **Done**, *new*. |
| `/model`, provider commands and skills in the `/` menu | **Done**, *new*; with `/review`, `/init` and the window's own actions, grouped as Codex groups them. |
| Edit an earlier prompt | **Done.** |
| Attach files; paste images; `@` paths | **Done.** |
| `@` a thread or a model; `#` a pull request; cite a reply | **Done**: conversations and single messages, in any project, *new*; a model, *new*, which the agent asked can start a conversation on; quoting a selection; `#` for a pull request, *new*, which puts its number in the prompt where T3 Code sends its title and description along. |
| Prompt stash; recall sent prompts with Up | **Done**, *new*. |
| Search by meaning | **Done**, *new*: `similar_search`, off by default, and `ginka similar`. Conversations and files of every project, with a model on this machine. |
| Suggested next prompt | **Done**, *new*, for every agent: `suggest_prompts`, off by default, and `session suggest`. Only for the conversation that is open. |
| Permission modes | **Partial**: read only, ask (edits pass, commands are asked about) and auto. None that leaves the routine approvals to the provider. |
| An approval remembered for the project, and taken back | **Done** for Claude and Codex, *new*, and wider: an exact command as well as Ginka's own tools. |
| Questions, approvals and plans as cards | **Done.** No files on an answer. |
| Activity log with diffs, zen mode, LaTeX | **Done.** Steps hidden while a turn runs, *new*; formulas, *new*: those in a sentence are shown in Unicode characters, or as TeX where there are none. |
| HTML visuals and MCP apps inline | **Missing.** |
| Voice input, read aloud | **Missing.** |
| Prompt links and thread links | **Done**, *new*, as `ginka://` links: prompt, repository, agent, model, pull request, and a conversation. T3 Code's go through its own site, which makes them clickable where only `https` is; Ginka has none. A pull request without a workspace opens a prompt that names it rather than a worktree on its branch. |

## Organizing work

| T3 Code | Ginka |
| --- | --- |
| Projects, scratch threads, worktrees, one prompt to several models | **Done.** |
| Search, pin, groups, archive | **Done** (folders are the groups). |
| Snooze, woken early by a question, an error or a message | **Done**, *new*: for an hour, three, until tomorrow, next Monday or woken; the CLI takes any length. |
| Settle, by hand and by rule | **Done** as archiving; the rules are *new*: idle for a number of days, or its pull request merged or closed. Off until turned on, where T3 Code's are on. No exception per thread other than a pin. |
| Move a thread to another project | **Done**, *new*, to any workspace or a new worktree. Files stay. |
| Side-by-side threads, pop-out windows | **Done**: compare view; *new*: a window of its own, which leaves the main window until it is closed. |
| Subagents shown and steered | **Partial**: Claude's are shown. |
| Agents starting and steering other threads over MCP | **Done.** |
| Scheduled tasks, run now, history | **Done.** |
| Webhook-triggered tasks | **Missing**; an inbound URL needs remote access. |
| Durable TypeScript workflows | **Missing.** |

## Code and Git

| T3 Code | Ginka |
| --- | --- |
| Turn, uncommitted and branch diffs; line comments to the agent | **Done.** |
| Commit, push, open a PR; written by an agent | **Done** through `gh`. |
| Rewind with or without files | **Done.** |
| Review, guide and merge PRs in the app | **Partial**: behind `--features github`. |
| Watch a PR and wake the agent | **Done**, *new*: `ginka watch-pr`, `ginka_watch_pr` and *Watch PR*. One per workspace; only comments by people who can push count, and a merge ends it without a wake. |
| Stacked PRs | **Done**, *new*: `ginka stack`, *New worktree on top…* and *Restack*. Kept by Ginka, not registered as a stack with GitHub; only the project's own repository. |
| GitLab, Forgejo, Bitbucket, Azure DevOps and others; several `gh` accounts | **Missing.** |
| Linear and Jira | **Out** (§3.2). |
| Several repositories in one project | **Done**, *new*: a new workspace has a worktree of every repository in its project; diffs, files, search, commits, pull requests and undo cover each. Only the project's own pull request can be watched. |
| Submodules; sparse checkout; custom layout scripts | **Missing.** |
| Setup scripts on a new worktree | **Done**: read from `.ginka/config.json` in each repository, edited in the window, and run once the user has allowed them, *new*. |
| Worktree cleanup rules | **Done**, *new*: `cleanup_archived_days`, off by default; only what loses nothing, and restoring makes the folder again. |
| Clone or publish a repository | **Done**, *new*: `project clone`, `project publish`, the add-project dialog and the Git surface. Publishing is to GitHub only. |

## Tools beside the conversation

| T3 Code | Ginka |
| --- | --- |
| Terminals that outlive the window | **Done.** |
| Browser with element picking | **Done** on macOS and Windows, with page sizes and Chrome's cookies (macOS). No recording or profiles. |
| Agents use the browser | **Done**, *new*: open, read, click, type, wait, evaluate, once the user allows it. No screenshots. |
| Files, editing, previews | **Done.** |
| MCP servers, per environment and project | **Partial**: lists and edits the vendors' own, and those for every agent. Not per project for the latter. |
| Skills, enabled and disabled | **Done.** Those inside Claude Code's plugins are not listed. |
| iOS and Android devices | **Missing.** |
| Window captures (SnapShots) | **Missing.** |
| 1Password references; secrets kept out of a prompt | **Missing.** |

## Usage, settings and operations

| T3 Code | Ginka |
| --- | --- |
| Tokens and cost by model, project and day, from the vendors' logs | **Done.** |
| Custom prices, model mapping, model filters | **Done**, *new*: `settings price`, and Settings; mapping from the CLI; filters in Reports and `usage --model`. |
| Rebindable shortcuts | **Done.** |
| Custom and imported themes, CSS, background images | **Partial**: light and dark. |
| Keep awake while agents work | **Done.** |
| Diagnostics, traces, OpenTelemetry | **Partial**: `ginka doctor` and the log. |
| Notifications | **Done** on macOS. |
| Background service | **Done**: the daemon starts itself. Not started at boot. |
| Managed policy | **Missing.** |
| Windows | **Missing.** |
| SSH hosts: the window on another machine's server | **Done** ([`hosts.md`](hosts.md)): Settings → Machines, one window per machine, and `--host` on every command. Nothing listens beyond loopback. |
| Agents handing work to a linked machine, for its GPU or platform | **Done**: `ginka_hosts`, `host` on the tools that start, follow and read a session, `ginka_session_wait`. Code travels by git. |
| Phone and web clients, T3 Connect, pairing, moving threads between machines, widgets, remote MCP | **Out** for v1 (Q1, §3.2). |
| Telemetry | **Out** by default (Q7). |

## Next, in order

Nothing small is left. What the tables above call partial or missing is open.
Each of the large ones — phone and web clients, workflows, devices — is a
milestone and needs its own design.
