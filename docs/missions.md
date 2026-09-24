# Missions

**Status: designed, not implemented.** §10 is the order it lands in and §11 is what is still open.

A *mission* is a piece of work too big for one conversation. One session, the **coordinator**, holds the goal and talks to the reader; it hands **tasks** to **worker** sessions, each in a worktree of its own, and the daemon tells it when they report, ask or stop. The reader writes to one conversation and looks at one list of what needs them.

It is the shape of Claude Code's Projects and of Orca's bots with supervised workers, run on this machine and with any agent Ginka drives: a Claude coordinator, Codex workers and a Gemini reviewer are one mission. Both were read for behaviour; no code is taken from either (roadmap R9).

The word is *mission* because *project* already means a registered repository (`projects`), and a mission may span several.

## 1. What exists, and what does not

An agent can already approximate this over MCP: create workspaces, start sessions in them, and message them. Four things are missing, and prompting cannot supply them.

| Missing | Why it cannot be left to the agents |
| --- | --- |
| A record of who started whom, and for what | The coordinator's memory of it goes with its context window, and the window has nothing to draw |
| Hearing that a worker stopped | Today a worker reports only if it remembers to. One that crashed, hit a limit or forgot is silence, and the coordinator either polls or waits forever |
| Shared context | Notes are daemon state, but no session is given them |
| A bound | An agent that starts agents has no natural stopping point |

Fan-out is a different thing and stays: one question, several independent answers, compared. Tickets stay too: work *outside* the task, which the reader starts. A mission's tasks are the work itself.

## 2. The pieces

- **Mission** — title, goal, instructions, the projects it may touch, its coordinator, its worker settings and limits (§7), and a state: `active`, `paused`, `archived`.
- **Coordinator** — an ordinary session in a scratch workspace of its own, started in `ask`. It is in no repository's checkout, so it cannot do the work itself by accident and two missions never share a directory. It reads the projects through Ginka's tools (`ginka_files`, `ginka_read_file`, `ginka_project_search`, `ginka_changes`).
- **Task** — a title, a self-contained spec, a project, the tasks it waits for, and a state (§3).
- **Attempt** — one session's try at a task. A retry with another agent is a second attempt at the same task, and the first stays readable.
- **Question** — something a worker or the coordinator cannot decide (§5).
- **Memory** — short facts every session of the mission is told (§6).
- **Mail** — what the daemon owes the coordinator and has not delivered (§4).

A mission needs Ginka's MCP bridge: without it a coordinator can start nothing. Creating one while the bridge is off, or no `ginka` is found, is refused with that reason.

## 3. A task's life

```text
planned ──► working ──► reported ──► done
               │  ▲         │
               │  └─────────┘  sent back
               ├──► waiting    asked a question; an answer returns it to working
               └──► stopped    ended without reporting, failed, or was cancelled;
                               sending it back or a new attempt returns it to working
any state but done ──► dropped
```

1. **A report is a claim, not a result.** `ginka_mission_report` moves a task to `reported`. Only the coordinator or the reader moves it to `done`, after looking at the diff. Nothing is merged, pushed or archived by reaching `done`.
2. **A report says how it went.** `succeeded` or `blocked`, a summary, and what was not done or not checked. Tests that found bugs are a `succeeded` test run; `blocked` means the worker could not do what was asked.
3. **The daemon adds what it can see for itself**: the branch, commits since the base, whether the worktree is dirty, and the files changed. These are read from git, so they are right when the summary is not.
4. **A turn that ends without a report is `stopped`**, whatever the session's own state says. An `Idle` session looks the same whether the agent finished or trailed off, so silence is never taken for success.
5. **Dependencies hold a start, not an order.** A task whose dependencies are not all `done` cannot be started, and the refusal names them. The daemon starts nothing by itself when they clear; it says so in the coordinator's mail. A cycle is refused when it is written.
6. **Sending a task back** (`ginka_mission_task_send`) is a follow-up on the same session and the same attempt. Starting again is a new attempt, in the same worktree unless a new one is asked for.

The reader can write in a worker's own conversation at any time. That turn belongs to the same attempt, and the coordinator hears how it ended like any other.

### Settling

The daemon settles attempts on its existing five-second tick, as it settles cron runs: it reads the session row and compares. It does not hang off `SessionStateChanged`, because an event missed across a restart is missed for good and a row is still there.

An attempt has ended when its session is not live, no process is running for it, and nothing unheld is queued behind it. The last two matter: between a turn and the queued follow-up after it, the row briefly says `Idle`.

An attempt is written, in state `starting`, before its workspace is created and its session started. A daemon that dies in between finds the row on the next start and settles it as failed; the reverse order would leave a worker nobody knows about.

## 4. Mail: how the coordinator hears

The coordinator starts workers and **ends its turn**. It does not poll, and its instructions say so. When something happens the daemon writes mail, and mail starts its next turn.

| Mail | When |
| --- | --- |
| `reported` | A worker reported |
| `stopped` | A turn ended with no report; carries the state, the session's summary and the tail of its last message |
| `question` | A worker asked something |
| `answered` | The reader answered a question the coordinator had raised |
| `waiting` | A worker is blocked on a permission only the reader can give |
| `ready` | The last dependency of a planned task is done |
| `changed` | The reader edited the goal, instructions, memory or a task |

1. **Mail is a table, not the session's queue.** Follow-ups queued behind a turn belong to the reader: they can be edited, reordered and deleted, and a stopped turn holds them. Mail in that queue would be held by an unrelated failure and mixed with what the reader wrote.
2. **It is delivered only when the coordinator is idle**, never steered into a running turn, and only after anything the reader has queued. The reader's words go first.
3. **Everything waiting goes as one message.** Three workers finishing together is one turn, not three. Mail waits ten seconds after the newest item before it is sent, and no longer than thirty after the oldest.
4. **Each item is headed by the daemon**, as messages between sessions are, naming the task, the attempt and the session. What a worker wrote is quoted beneath and labelled as a worker's words. It is information about the work; it does not speak for the reader.
5. **Long reports are cut**, to 2,000 characters each and 12,000 in all, and name the tool that reads the rest.
6. **Delivery is recorded in two steps**: claimed, then delivered once the prompt is in the transcript. Each message carries a delivery id, so a restart in between looks for that id in the transcript rather than guessing. Nothing is lost and nothing is sent twice.
7. **A coordinator that failed or was cancelled is not restarted by mail.** Somebody pressed stop, or something is wrong that another turn will not fix. Mail accumulates, the mission shows why it is held, and the reader's next message or *Resume* lets it go.

That last rule covers a daemon restart. Sessions running when the daemon died are marked failed on the next start, so a mission caught mid-turn waits for the reader. One whose coordinator was idle carries on, and its first mail is the workers that did not survive.

## 5. Questions and permissions

Shipped drivers mostly cannot raise a question natively, so a worker asks with a tool: `ginka_mission_ask` records the question, with optional choices, and returns at once. The worker ends its turn, and the task is `waiting`. This works the same on every driver, and a worker that is waiting costs nothing.

1. **A worker's question goes to the coordinator**, which usually knows. It answers with `ginka_mission_answer`, or passes it to the reader.
2. **A coordinator's question goes to the reader**, as does one it passes on. Those are what **Needs you** lists. The answer is delivered to whichever session asked.
3. **The first answer stands.** A second is refused and told what the first was.
4. **A native permission request is the reader's alone.** Where a driver raises one (ACP today), the worker's session is `AwaitingInput`, it appears under **Needs you**, and it is answered through the existing response path. The coordinator is told that the worker is waiting and is given no tool to approve it: an agent that grants another agent's permissions makes the access mode mean nothing.

## 6. What every session is told

Each session of a mission gets a **brief** in front of its first prompt, through the same preamble a hand-off digest uses, so the transcript keeps the reader's words and the agent gets both:

- the goal and the instructions;
- the memory, in full;
- the role: what this session is, which tools it has, and how it ends its turn;
- for a worker, its task's spec and what its dependencies reported; for the coordinator, the task list.

A worker's repository still speaks for itself: `AGENTS.md`, `CLAUDE.md` and the agent's own skills load as they do for any session there.

**Memory** is a list of one-line facts, each with an id, who wrote it and when: "the staging API is read-only", "the reader wants one pull request per repository".

1. **Lines are added and removed, never rewritten as a whole.** A document that several sessions read at the start of a turn and save at the end loses whichever was saved first.
2. **The reader and the coordinator write it. Workers do not.** A worker puts what it learned in its report, and the coordinator keeps what is worth keeping. Workers read issues, web pages and dependencies; a line one of them could save directly would be an instruction to every later session, written by whoever wrote the page.
3. **It is bounded**: 200 lines of at most 500 characters, and 16,000 characters together. A full memory refuses a new line and says so, because dropping the oldest silently loses the decision everything else rests on.
4. **Removed lines are kept**, with who removed them, so a wrong removal can be undone.

### Keeping it current

A resumed vendor thread still holds the brief from its first turn. The brief is sent again, whole, when its revision has moved since that session last had it, and on the first turn after a compaction. A running worker is not interrupted by a change; the coordinator can write to it.

**This needs a fix first.** A follow-up dispatched from the queue is built inside the supervisor from the previous turn's spec with the preamble cleared (`agent.rs`, `run_process`), so it never passes through the place that adds one. It is also why `/goal` is absent from queued turns today, though §4.4 of the roadmap says every turn has it. Both paths have to build a turn in one place before a brief can be relied on.

## 7. Bounds

Agents starting agents is the one feature here that can spend a month's allowance overnight. The daemon enforces these; a prompt does not.

| Limit | Default | What happens at it |
| --- | --- | --- |
| Workers running at once | 3 | The start is refused and says to wait for mail |
| Coordinator turns started by mail since the reader last wrote | 20 | The mission pauses and asks the reader |
| Attempts at one task | 3 | The start is refused; the reader can allow another |
| Depth | 1 | A worker cannot start workers, create missions or start sessions |

1. **Access is the reader's setting.** A mission has one access mode for its workers, `ask` unless set, and the coordinator can start a worker with less, never more. The form has to say what `ask` costs: headless, Claude refuses a command it would have asked about, so an `ask` worker edits files and commits through `ginka_commit` but cannot run the tests. It reports them as not run, and a mission that needs them run is one the reader sets to `auto`.
2. **So are the agents and accounts.** The coordinator may choose among the agents the mission allows. A worker runs on its provider's active account, like any other chat. A worker that hits a rate limit is `stopped`, with the reset time when it is known, and nobody moves it to another login (`docs/accounts.md` §7).
3. **Projects are an allowlist.** A task in a project the mission does not name is refused.
4. **Pausing** stops mail and new starts. Workers already running carry on, and their reports wait. *Pause and stop workers* is a separate action.
5. **These are guard rails, not a sandbox.** The bridge knows its session from `GINKA_SESSION`, which is an id and not a secret, and a worker in `auto` has a shell with `ginka` on its `PATH`. What contains an agent is still its access mode and the vendor's own sandbox.

For the depth rule to mean anything, the daemon has to know who is asking: `StartSession`, `CreateWorkspace`, `FanOut` and `StartTicket` from a bridge whose session is a worker are refused. They carry no caller today, so the bridge adds one.

## 8. Data and protocol

One migration, numbered when it lands. Ids are text, as everywhere.

- `missions` — id, title, goal, instructions, `coordinator_session`, state, why it is held, worker access mode, allowed agents, the limits, `brief_revision`, `auto_turns` since the reader last wrote, timestamps.
- `mission_projects` — mission and project name. Text, not a foreign key, so removing a project does not rewrite the mission's history.
- `mission_tasks` — id, mission, position, title, spec, project, state, timestamps. `mission_task_deps` — task, and the task it waits for.
- `mission_attempts` — id, task, session, workspace, agent, state, outcome, report, what git said, started and ended.
- `mission_questions` — id, mission, asking session, task, text, choices, whether it is with the coordinator or the reader, answer, who answered, timestamps.
- `mission_memory` — id, mission, text, author, added, removed and by whom.
- `mission_mail` — id, mission, kind, subject, body, created, `delivery`, delivered.
- `mission_briefs` — session, and the revision it last had.

Sessions gain no column. Whether one is a coordinator or a worker is a lookup, and deleting a session leaves its attempt and report behind.

**Requests**, each with a CLI verb and an MCP tool (rule 3):

| | CLI | MCP | Who |
| --- | --- | --- | --- |
| Create, list, show | `ginka mission new\|list\|show` | `ginka_missions`, `ginka_mission_show` | reader; reading, anyone |
| Edit, pause, resume, archive | `ginka mission edit\|pause\|resume\|archive` | — | reader |
| Add, edit, drop, finish a task | `ginka mission task add\|edit\|drop\|done` | `ginka_mission_task_save`, `ginka_mission_task_close` | reader, coordinator |
| Start, or send back | `ginka mission task start\|send` | `ginka_mission_task_start`, `ginka_mission_task_send` | reader, coordinator |
| Report | — | `ginka_mission_report` | worker |
| Ask, answer | `ginka mission questions\|answer` | `ginka_mission_ask`, `ginka_mission_answer` | as §5 |
| Remember, forget | `ginka mission memory add\|remove` | `ginka_mission_remember`, `ginka_mission_forget` | reader, coordinator |

Two gaps are deliberate. An agent cannot create, resume or unpause a mission, because that would undo §7's bounds. Reporting has no CLI verb, because a report belongs to the session making it. A bridge lists only the mission tools its session can use, so an ordinary chat is shown the two that read; `tool_list` takes no caller today and has to.

One event, `MissionChanged { mission }`; clients re-read, as for tickets and cron. The protocol version advances.

**Where the code goes.** Storage, the task and attempt state machines, mail batching, the brief and the limits are `ginka-core::mission`, testable without a daemon. Running is `ginka-core::service::mission`, next to `service::cron`, and starts sessions through the same paths a person's request takes, so a worker gets its checkpoint, its project's setup and its place in the sidebar like any other. The tick is the daemon's.

## 9. In the window

**Missions** is a place in the rail, with Inbox, Notes and Scheduled.

- **The list** — each mission's title, how many things need the reader, and how many workers are running. Missions that need the reader come first.
- **The centre** — the coordinator's conversation: the ordinary transcript and composer. Mail is drawn as one folded row per delivery ("3 workers reported"), not as a message the reader sent.
- **The right panel** — **Needs you** first, with answers given in place; then tasks by state. A task row shows its agent, state word and glyph, branch and changed-file count; it opens the worker's conversation in its own workspace, where the diff, files and terminal already are. Goal, instructions, memory and limits are a second tab.

Workers also appear in their projects' session lists, with a chip that leads back to the mission. A new mission is a form: goal, projects, agents and access mode, with the limits folded away.

Keyboard, reduce-motion and never-by-colour-alone apply as everywhere (`docs/ui.md` §7). When this is built its layout moves to `docs/ui.md` §3.

## 10. Order of work

1. **One turn builder** for sent and queued follow-ups (§6), with a test that `/goal` reaches a queued turn. Useful without the rest.
2. **The engine** — missions, tasks, attempts, settling, mail, questions, limits and the goal-and-instructions brief, over the CLI and MCP. This is the smallest version worth using. It is done when the scripted agent can run a mission end to end: two workers in two projects, one reporting and one exiting silently, a question passed to the reader and answered, and a daemon restart in the middle, with no mail lost or repeated.
3. **Memory** (§6).
4. **The window** (§9).
5. **Ways in** — `mission` as a cron scope, which writes to the coordinator instead of starting a new conversation, and then as a Slack or GitHub binding's target. A sender keeps the access ceiling that binding has today.

What the tests pin, beyond the scenario above: settling during the gap between a turn and its queued follow-up; mail held by a cancelled coordinator; a crash between claiming and delivering; each limit; a worker refused each tool it must not have; and a memory line added while another is removed.

## 11. Open

| # | Question | Leaning |
| --- | --- | --- |
| 1 | Does the coordinator start workers at once, or propose a plan first? | At once, within the limits: creating a mission is asking for it. A *plan first* switch on the form holds every task at `planned` until the reader starts it |
| 2 | Can an existing conversation become a mission? | Later. `session fork` already carries a bounded digest to a new session, and a coordinator could start from one |
| 3 | Should workers start from a shared integration branch? | No. Each starts from its project's default branch unless the task names a base. A dependent task usually names its dependency's branch, and the coordinator can say so |
| 4 | Should a finished worker's worktree be archived automatically? | No. It holds the only copy of unmerged work. The mission lists the finished ones and archives those the reader picks |
| 5 | Does a claude coordinator in `ask` need anything beyond the pre-allowed bridge? | Check before stage 2, along with each other driver: a coordinator whose tool calls are refused headlessly is a mission that does nothing |

**Not here:** pull-request watching and CI follow-up, missions shared between people, workers on other machines, and group conversations between agents. A mission runs while this machine is awake and the daemon is up, as cron does.
