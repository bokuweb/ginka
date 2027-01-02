---
name: ginka-start
description: Start another coding agent through Ginka in a worktree of its own — one attempt, or several at once to compare. Use when asked to hand a task to another agent, run agents in parallel, or try several approaches.
---

# Start an agent with Ginka

Ginka runs agents (Claude Code, Codex, Gemini, OpenCode) in git worktrees,
through a daemon the `ginka` command talks to. Everything below is a shell
command; add `--json` to any of them for machine-readable output.

1. Find the project and a workspace to run in:

   ```bash
   ginka project list
   ginka workspace list <project>
   ginka agents                      # which agents are installed and signed in
   ```

   A new worktree on a new branch, so the work stays apart from yours:

   ```bash
   ginka workspace new <project> <branch>
   ```

2. Start the agent there with its first prompt. It prints the session id.

   ```bash
   ginka session start <project>/<branch> "<prompt>" --agent claude
   ```

3. Or ask the same question several ways at once — one worktree per attempt,
   branches named `<prefix>-1`, `<prefix>-2`, …:

   ```bash
   ginka fan-out <project> <prefix> "<prompt>" --agent claude --agent codex
   ```

Then follow it with the `ginka-chat` skill. Pick an agent that `ginka agents`
reports ready; give the prompt everything the other agent needs, since it
does not see this conversation.

## On top of work not merged yet

To send a large change to review in parts, build each on the one before:

```bash
ginka stack new <project>/<branch> <next-branch>   # commit there first
ginka pr <project>/<next-branch>                   # against <branch>
ginka stack restack <project>/<branch> --push      # after <branch> changed or was merged
```

A restack is refused while an agent works anywhere in the stack.

## On another machine

When the task needs what this machine lacks, such as a GPU or another operating
system, see whether one that has it is linked:

```bash
ginka host list                   # the linked machines
ginka host check <name>           # what one has
```

Leave alone a machine the list marks as not offered to agents.

Every command above takes `--host <name>` and then happens there. Ids and paths
are that machine's, and files are not shared, so send the code by git:

```bash
git push -u origin HEAD
ginka --host <name> project list
ginka --host <name> workspace new <project> <new-branch> --base origin/<your-branch>
ginka --host <name> session start <project>/<new-branch> "<prompt>" --agent claude
ginka --host <name> session wait <session>
```

Tell that agent to commit and push what it makes, then fetch its branch.
