# The UI debug socket

A development-only way to read and drive the app's window from a shell, so a
change to a view can be checked without a person looking at it. It is what CDP
is to a browser, cut down to five commands.

## Running it

It needs both a build feature and an environment variable:

```bash
export GINKA_HOME=/tmp/ginka-ui   # a scratch state directory, never your own
cargo build -p ginka-daemon
GINKA_UI_DEBUG=1 cargo run --features ui-debug
```

The window then listens on `$GINKA_HOME/ui-debug.sock`, readable by this user
only. Keep `GINKA_HOME` short: macOS limits a socket's path to 103 bytes, and
the volume must support Unix sockets (exFAT does not).

## Commands

One command per line; each is answered with one line of JSON, either
`{"ok":true,"result":…}` or `{"ok":false,"error":"…"}`.

| Command | What it does |
|---|---|
| `tree` | The accessibility tree: `id`, `role`, `label`, `value`, `focused`, and `bounds` as `[x, y, width, height]` (macOS only) |
| `state` | What the window believes it is showing: place, workspace, open panels, picker, composer text |
| `key cmd-k h i` | Presses keystrokes in order, in GPUI's notation |
| `click <id>` / `click <x> <y>` | Left-clicks the middle of an element (macOS only), or a point in the window |
| `screenshot /abs/path.png` | Writes the current frame as a PNG |

```bash
echo 'click new-chat' | nc -U "$GINKA_HOME/ui-debug.sock"
```

Every command redraws first, so a covered window answers for its present state.
Work that waits on the daemon finishes later: ask `state` or `tree` again.

## Making an element visible to it

An element is in the tree only when it has both an id and a role. Use
`ginka_ui::ui_debug::Named`:

```rust
div().named("new-chat", Role::Button, label)
```

The id must be unique in the window and must not depend on the language. The
same call is what makes the control exist for a screen reader, so new controls
should have it whether or not anyone means to debug them.

## Limits

- It can press anything the user can, so a release build with the feature on
  does not compile, and no product feature may depend on it. What an agent needs
  from Ginka belongs in the daemon's protocol (`AGENTS.md` rule 3).
