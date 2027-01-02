# Following a pull request until it is ready

**Status: design, not implemented.** What exists today is the watch of
2027-01-02 (`ginka_core::pr_watch`, `service::pr_watch`): started by hand, it
wakes a conversation with news. This document is what turns that into
*following*: on by default, bounded, and ending in a verdict for the reader.

## 1. What the reader gets

A pull request opened from a workspace is followed from then on, without being
asked. The conversation that worked on it fixes failed checks, answers review
comments in code and resolves conflicts. The reader is told when it is
**ready**, and when it **needs them**, and not about each step between.

Ginka never merges, approves, marks a draft ready, or writes on the pull
request. Those stay the reader's.

## 2. What is there and what is missing

| | Today | Here |
| --- | --- | --- |
| Start | *Watch PR*, `ginka watch-pr`, `ginka_watch_pr` | By itself (§3) |
| Turning it off | Deletes the row | Keeps it, or the next poll would start it again (§3.3) |
| Failed checks, conflicts | Wake the conversation, **without a limit**: every push that fails again is news, and resets the comment count | At most five in a row (§5) |
| The agent's instructions | "Fix it in the code"; nothing about pushing | Commit and push to this branch (§4) |
| All checks passed | A turn, to say nothing needs doing | No turn; the reader is told (§6) |
| Draft, required review, open threads | Not read | Part of the verdict (§6) |
| Cancelled checks | Silent: neither failed nor passed | Shown, and the reader is told (§6) |
| Review bots | Never wake anyone | Those the user names (§7) |
| Cost of a read | At least four `gh` calls a minute each | One query, less often when quiet (§8) |

## 3. Starting

### 3.1 When

A watch begins when all of these hold:

- `watch_pull_requests` is on in the daemon's settings. **It is by default.**
- The pull request is open (a draft counts), from the workspace's branch in
  the same repository, and was **opened by the login `gh` is signed in with**.
  A worktree made to look at someone else's branch must not start pushing to
  it.
- There is no row for this pull request's number, whatever that row says.
- It was created after this feature was installed. Migration time is stored
  once, so updating does not set agents to work on every old pull request.
- The workspace has a conversation to wake (§3.2).

Two places look. `CreatePullRequest` and `CreateGeneratedPullRequest` know at
once. An agent that ran `gh pr create` itself is found by the two-minute
pull request poll, which has to ask for `author` and `createdAt` as well.
Both call one function, so the rules cannot differ.

### 3.2 Which conversation

The one that asked, when the request came over MCP; otherwise the workspace's
latest, as today. Passed over, leaving the pull request unwatched until someone
asks:

- a conversation in `read-only`, which could not fix anything;
- one a chat channel started. Its turns are budgeted per sender
  (`docs/connectors.md` §8), and nobody sent these;
- an aside (`Session.side_of`).

A conversation's access mode is not changed. In `ask`, a wake may stop on an
approval, and that is *needs you*.

### 3.3 Off

- **One pull request:** the button that says it is being watched,
  `ginka watch-pr <workspace> --off`, `ginka_watch_pr {watch: false}`. The row
  stays with `WatchEnd::TurnedOff`.
- **Everywhere:** Settings, or `watch_pull_requests: false`. This stops new
  watches and leaves those going on, which the setting's description says.
- Stopping the conversation ends the watch, as today. It does not come back by
  itself, because the row is there. Turning it on by hand replaces the row.

A pull request with a new number is a new one, and starts again.

## 4. What the agent is told

The message stays as it is (who and where, never what was written), with three
additions:

- **Push.** "Commit the fix and push it to this branch. Do not force-push,
  merge, close, or write on the pull request." Without it the loop depends on
  the agent thinking of it.
- **A stack is restacked.** In a workspace with a recorded parent, a conflict
  is answered with `ginka_restack`, not by merging the base in, which would
  put the parent's commits into this branch. Its guarded push is the one
  exception to the line above.
- **Which attempt it is**, from the second: "attempt 3 of 5". An agent that
  knows its last fix did not work looks further.

Review threads are not answered or resolved by the agent: it would be speaking
in public under the user's name, by default. They count as open until a person
resolves them (§6).

## 5. Limits

Following by default means spending by default, so each way of going on
forever has an end:

| Limit | Value | Starts over when |
| --- | --- | --- |
| Wakes in a row about failed checks or conflicts | 5 (`MAX_FIX_WAKES`) | every check passes, or the user writes in the conversation |
| Wakes in a row about comments alone | 10 (today's) | news of another kind, or the user writes |
| Failed reads in a row | 8 (today's) | a read succeeds |

The first ends the watch with `WatchEnd::StillFailing` and tells the reader.
Turning it on again gives five more.

A wake with both failures and comments counts as a fix. So comments cannot
reset the fix count, and the two counts cannot take turns resetting each other:
only the events above reset the first. A watch's own message goes through the
same queue as the user's, so it has to be marked as the daemon's or it would
reset the count it is counted by.

A usage limit needs nothing new: the queue already waits for the window to
reset, and a conversation with messages waiting is not read for.

## 6. Ready

The daemon derives one `Standing` from each read. It is a pure function of the
`Reading` and whether the conversation is working. The first line that fits
wins:

| Standing | When | The reader is told |
| --- | --- | --- |
| `Working` | the conversation is working or has messages waiting | — |
| `NeedsYou` | it asked something, a check was cancelled, or the watch gave up | yes |
| `Fixing` | a check failed, changes were requested, or it conflicts | — |
| `Checking` | a check is pending, or the host has not worked out whether it merges | — |
| `InReview` | a review is required and missing, or threads are open | yes, once per commit |
| `Ready` | none of the above | yes, once per commit |

- **`UNKNOWN` is not mergeable.** GitHub answers it for a while after each
  push.
- **No checks** is `Checking` until the same commit has had none for three
  minutes, since checks take a moment to appear. After that it has none.
- **A draft** can be `Ready`; the words say it is still a draft.
- A `Fixing` whose news was already told, where the agent decided that nothing
  needs doing, becomes `NeedsYou`: nobody else will move it.

`Ready` starts no turn. The exception is a watch the agent itself began with
`ginka_watch_pr`: the tool promises to wake it when checks pass, and it may
have work that waits for that.

**In the window.** The pull request's row in the Git surface says the standing
in words beside the button, with what is open ("2 threads open"). The sidebar
row shows `Ready` and `NeedsYou` only. Two kinds of notification are added and
follow the project's mute. A turn that a watch began posts no *Finished*
notification, or each fix would announce itself; a question or a failure still
does.

**Elsewhere.** The standing is on `PullRequestWatch`, so `ginka workspace list
--json`, MCP and `ginka tui` read the same verdict.

## 7. Who can wake it

As today: owners, members and collaborators. Strangers never do.

Bots are strangers to GitHub, so a review bot the team relies on is ignored.
`trusted_reviewers` names those that count, per project, empty by default. An
entry matches only an account GitHub says is a bot: a person could take the
same login. There is no MCP tool for it, since an agent must not widen who can
instruct it. Comments from a bot count toward the ten, which ends two bots
talking to each other.

## 8. Reading

One `gh api graphql` query replaces the calls for the view, the checks, the
line comments and the login: state, draft, head, `mergeable`,
`reviewDecision`, the head commit's `statusCheckRollup`, reviews, comments,
`reviewThreads { isResolved }`, each author's `__typename`, and `viewer`. At
today's four REST calls a minute, twenty followed pull requests would come
close to the 5,000 an hour a login has, and following by default makes twenty
ordinary.

The beat is a minute while something is expected (`Working`, `Fixing`,
`Checking`) and five minutes after half an hour without a change. The
end of a turn in the workspace makes it due at once, since that is when a push
has happened.

Parsing is tested against recorded answers, including a check run, a commit
status, a bot, a deleted account and `UNKNOWN`. Nothing in the suite calls
GitHub.

## 9. Data and protocol

`pull_request_watches`, next migration:

- `fix_wakes INTEGER NOT NULL DEFAULT 0`
- `wake_on_pass INTEGER NOT NULL DEFAULT 0`, set when an agent began it
- `standing TEXT`, the last one derived, so a restart does not announce it
  again

Protocol, next version: `PullRequestWatch.standing`, and
`WatchEnd::{TurnedOff, StillFailing}`. Settings: `watch_pull_requests` (true)
and, per project, `trusted_reviewers`. No new request: `WatchPullRequest` does
what it did, except that `watch: false` keeps the row. A forgotten workspace
still deletes its own.

## 10. Order of work

Each step is useful alone, and the default comes only after its limits:

1. **Bounds.** `MAX_FIX_WAKES`, `StillFailing`, `TurnedOff` with the row kept,
   and the wording of §4. This also fixes the unlimited loop there is now.
2. **The query** of §8 in place of the four calls, with the same `Reading`.
3. **Standing** and its notifications; passing no longer costs a turn.
4. **On by default** (§3), with the setting.
5. **Named bots** (§7).

Tests worth naming, at the service level with handed-in readings as
`agent_sessions.rs` does now: a sixth failure in a row wakes nobody and says
why; turning it off survives the next poll and a restart; an old pull request
and someone else's are not picked up; `Ready` is announced once per commit,
also across a restart; a green read starts no turn unless the agent asked.

## 11. Left out

- **Merging when ready.** GitHub's auto-merge does it, for those who want it.
- **Waiting on other things** (a command, another conversation). The same
  wake, and worth a design of its own once this one has been lived with.
- **A goal and a watch together.** An active `/goal` starts the next turn at
  once, so the agent spends goal turns while checks run. Holding the goal while
  the standing is `Checking` looks right; to be decided with step 3.
- **Other repositories of the workspace.** Only the project's own is watched,
  as today.
