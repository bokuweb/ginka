# GitHub issues as a trigger

**Status: implemented, apart from the window.** The decisions are `ginka-core::connector::github`, the poller is `ginka-daemon::connectors::github`, and `ginka github status|allow|test` is the client. It is a second connector beside Slack (`docs/connectors.md`) and shares its session origins, dedup set, delivery ledger and sender budget.

An allowed person puts a label on an issue, or comments `/ginka …` on it, and an agent starts on this machine in a worktree for that issue. The session appears in the window like any other.

## 1. What starts an agent

| Trigger | When | Who is checked |
| --- | --- | --- |
| `label` (default) | An open issue carries the binding's label (`ginka` unless set) | **Whoever applied the label**, from the issue's event history |
| `opened` | A new issue is opened | The issue's author |
| A `/ginka <request>` comment, with either | On an open issue | The comment's author |

1. **The label is not the grant; the person who applied it is.** Issue templates apply labels on behalf of whoever opens the issue, and bots apply them too, so the presence of a label proves nothing. The latest `labeled` event must be by someone in `allowed_users`.
2. **An empty `allowed_users` denies everyone**, as it does for Slack. There is no `allow_all`. Logins compare without case.
3. **Nothing from before the binding was first polled counts.** The first poll records the time and starts nothing, so turning this on does not run an agent over a backlog.
4. **One session per issue.** A label on an issue a session already answers does nothing; `/ginka <request>` continues that session.
5. **`/ginka stop`** cancels the turn; **`/ginka new`** lets the next request start a fresh session. `/ginka` alone asks for the issue to be worked on. The command must open the comment. It is a slash word rather than an @-mention because `@ginka` on GitHub belongs to a stranger and would notify them.
6. **Edited comments are ignored.** People with write access can edit someone else's comment, and its author does not change when they do.
7. **Pull requests are ignored**, although GitHub's API lists them as issues.
8. **A request that cannot run yet waits; it is not dropped.** Past `max_concurrent`, past the hourly budget, or while the issue's session is in the middle of a turn, the request stays unhandled on GitHub and the next poll looks at it again. There is no queue to lose in a restart.

## 2. What the agent is told

The issue's title and body are quoted and labelled as untrusted: anyone may have written them, whoever asked. The request itself is the allowed person's comment, or "work on this issue". Other people's comments are not included; the prompt gives the issue's address.

Labelling tells the agent to *read* a stranger's text, and prompt injection is not solved by quoting. What limits the damage is the binding's `access_mode`, which nothing on GitHub can raise, and the worktree per issue.

## 3. Answers

`"reply": false` is the default: nothing is written to GitHub. With `true`, the turn's answer is posted as a comment **from the account `gh` is signed in to**, with a line saying an agent wrote it and a hidden marker that keeps the poller from reading it back. Failures and questions post a fixed sentence without details, because an error can contain local paths and an issue may be public. An answer of exactly `NO_REPLY` posts nothing. Only turns asked for on GitHub are answered there; what is typed in the window stays in the window.

Questions and permission requests are answered in Ginka, not on the issue.

## 4. Settings

```json
{
  "connectors": {
    "github": {
      "enabled": true,
      "poll_secs": 60,
      "allowed_users": ["octocat"],
      "turns_per_hour": 30,
      "bindings": [
        {
          "repo": "octocat/hello",
          "project": "hello",
          "agent": "claude",
          "access_mode": "ask",
          "trigger": "label",
          "label": "ginka",
          "worktree": "per_thread",
          "max_concurrent": 1,
          "reply": false
        }
      ]
    }
  }
}
```

`worktree` is `per_thread` by default, which here means a worktree on `issue-<number>`; `shared` uses the project's own checkout and runs one at a time. `poll_secs` is at least 15. A repository is bound once. Unknown keys are refused. The daemon reads the file at start; `ginka github allow` takes effect at once on a connector that is already hosted.

## 5. How it reaches GitHub

Through `gh api`, as pull requests already do (`git::create_pull_request`). Ginka holds no GitHub token, and polling needs no public address, app or webhook. A quiet binding costs two requests a poll. Each call is killed after 30 seconds.

`connector_cursors` (migration 0017) keeps, per repository, when the binding was first polled and how far the comments have been read. The cursor does not move past a request that is still waiting.

## 6. Not here

- Webhooks: they need a public address, or a relay (roadmap Q1).
- Pull request comments, CI failures, Linear and Jira.
- An origin chip and the connector's state in the window; `ginka github status` shows the latter.
