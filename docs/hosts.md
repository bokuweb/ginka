# Other machines

Ginka on one computer can use Ginka on another: to work in a window whose
agents, files and terminals are over there, and to let an agent here hand a job
to the machine that can do it — the one with the GPU, the other operating
system, the memory.

## Setting one up

Both machines need Ginka, in versions that speak the same protocol; a
connection between two that do not says so. The other one needs an ssh server,
and logging in must ask for nothing: a key, in your agent or without a
passphrase, and a host key you have already accepted.

```bash
ginka host add gaming-pc me@192.168.1.20
```

The destination is whatever `ssh` takes, so a `Host` in `~/.ssh/config`, with
its port, key and jump host, works by name. Left out, it is the name itself.
`host add` connects, starts the daemon there if there is none, and prints what
the machine has:

```
gaming-pc   linux x86_64, 32 CPUs, 64 GB, RTX 4090 (24 GB)
```

If it says `ginka: command not found`, the shell ssh runs has a shorter `PATH`
than yours, which is usual with Homebrew. Give the full path:

```bash
ginka host add mac-studio studio.local --ginka /opt/homebrew/bin/ginka
```

**Settings → Machines** does the same.

## Using it yourself

`--host` runs any command there instead:

```bash
ginka --host gaming-pc project add /home/me/src/comet
ginka --host gaming-pc session start comet/kernel "train it" --agent claude
ginka --host gaming-pc session wait <session>
```

Paths are that machine's, so a project's folders, and the one to clone into,
are given by their full path; the window has a field to type them in. Commands that
happen in your terminal (`doctor`, `account login`, `workspace index`,
`session resume --run`) run in a terminal there.

`ginka --host gaming-pc tui` follows and answers the conversations there from
this terminal. If that connection drops it tries again every ten seconds.

For a window, choose *Open window* in Settings → Machines, or *Open a window on
…* in the palette. It is a separate window, named in the sidebar, with tabs and
layout of its own. When the machine goes away the window keeps what it last
showed, says why, and reconnects when it can. The agents over there never
notice: they belong to their daemon, not to the window.

The browser surface is the window's own, so it runs here and `localhost` in it
is this machine. Opening a file in an external editor, and language servers,
are offered only for this machine.

## Letting agents use it

An agent Ginka starts here is told which machines are linked and can ask what
each has (`ginka_hosts`). Most of its tools then take a `host`. Asked for
something this machine cannot do, it can:

1. commit and push its branch here,
2. cut a workspace there from `origin/<branch>`, which Ginka fetches first,
3. start a session there with a prompt that stands on its own,
4. wait for it with `ginka_session_wait`, and
5. fetch the branch the other agent pushed.

So the repository has to be registered on both machines, with a remote both can
reach. Files are not shared or copied; a dataset or a model lives where it is.

What to know before linking a machine:

- **An agent here can act there**, with your account on that machine: start
  agents, run saved commands, commit and push. Claude Code is given Ginka's
  tools without asking you about each call, and that includes calls with a
  `host`.
- `--no-agents`, or *Agents may use it* in Settings, keeps a machine from
  Ginka's tools: agents are neither told of it nor let in through them. It is
  not a wall. An agent that may run any command can run `ssh` too, as it could
  before the machine was linked.
- **Approvals are per machine.** Where an agent does ask, always allowing one of
  Ginka's tools here does not allow it on another machine.
- The agent there runs under that machine's settings, logins and approvals, and
  waits there if it asks something. `ginka_session_wait` returns when it does.
- Agents have no tool to link machines.

`ginka machine` shows what Ginka can tell about a machine. GPUs are read from
`nvidia-smi`, and on macOS from the system; others are not listed.

## How it works

Nothing listens on the network. The client runs

```
ssh -T -o BatchMode=yes … -- <destination> "<ginka> daemon stdio"
```

and `ginka daemon stdio` starts the daemon if need be, prints its handshake on
one line behind the prefix `ginka-stdio `, and copies bytes between its stdio
and the daemon's loopback socket. Everything after that line is the ordinary
WebSocket protocol, so the daemon cannot tell such a client from a local one,
and there is nothing a local client can do that a remote one cannot.
Authentication and encryption are ssh's. Anything a login shell prints before
the prefix is skipped.

`~/.ginka/hosts.json` holds the machines. It is the client's configuration, as
`~/.ssh/config` is, and not daemon state: it says which daemon to ask, which
cannot be asked of a daemon. A window on another machine is a process of its
own (`ginka --host <name>` to the app), with its view state in
`~/.ginka/hosts/<name>/`, because workspaces on two machines may share a name
and two processes cannot share a browser profile.

`GINKA_SSH` names another `ssh` to run.

Not here: moving a running conversation between machines, a phone or web
client, and a relay for machines ssh cannot reach.
