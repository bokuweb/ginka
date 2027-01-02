//! The development-only socket that reads and drives this window.
//!
//! Compiled in by the `ui-debug` feature and started only when
//! `GINKA_UI_DEBUG=1`; `docs/ui-debug.md` is how to use it. It is deliberately
//! not part of the daemon's protocol: it can press anything the user can, so
//! no product feature may depend on it (`AGENTS.md` rule 3).

use crate::shell::Shell;
use anyhow::{Context as _, Result};
use ginka_core::Paths;
use ginka_ui::ui_debug::{Command, ENABLE_ENV, SOCKET_FILE, Target, reply};
use gpui::*;
use serde_json::{Value, json};
use smol::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use smol::net::unix::{UnixListener, UnixStream};
use smol::stream::StreamExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

/// Listen for commands aimed at `window`, if the environment asks for it.
///
/// A socket that cannot be opened is logged, not fatal: the window is still
/// worth having without it.
pub fn start(paths: &Paths, shell: &Entity<Shell>, window: &Window, cx: &mut App) {
    if std::env::var(ENABLE_ENV).as_deref() != Ok("1") {
        return;
    }
    let path = paths.root().join(SOCKET_FILE);
    let listener = match bind(&path) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(path = %path.display(), "ui debug socket: {error:#}");
            return;
        }
    };
    tracing::warn!(path = %path.display(), "ui debug socket is open: it can drive this window");

    let window = window.window_handle();
    let shell = shell.downgrade();
    cx.spawn(async move |cx| {
        let mut incoming = listener.incoming();
        while let Some(stream) = incoming.next().await {
            let Ok(stream) = stream else { continue };
            let shell = shell.clone();
            // One task each, so an idle connection does not hold up the next.
            cx.spawn(async move |cx| {
                if let Err(error) = converse(stream, window, shell, cx).await {
                    tracing::debug!("ui debug connection: {error:#}");
                }
            })
            .detach();
        }
    })
    .detach();
}

/// Open the socket for this user only, replacing one a dead window left.
fn bind(path: &Path) -> Result<UnixListener> {
    if std::os::unix::net::UnixStream::connect(path).is_ok() {
        anyhow::bail!("another window is already listening");
    }
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let listener = UnixListener::bind(path).context("binding")?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Answer each line of one connection until it closes.
async fn converse(
    stream: UnixStream,
    window: AnyWindowHandle,
    shell: WeakEntity<Shell>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let mut lines = BufReader::new(stream.clone()).lines();
    let mut stream = stream;
    while let Some(line) = lines.next().await {
        let line = line?;
        let result = match Command::parse(&line) {
            Ok(command) => window
                .update(cx, |_, window, cx| run(command, &shell, window, cx))
                .unwrap_or_else(|error| Err(error.to_string())),
            Err(error) => Err(error),
        };
        stream.write_all(reply(result).as_bytes()).await?;
    }
    Ok(())
}

/// Run one command against the frame as it stands now.
///
/// The window is redrawn first rather than waiting for the display: one that
/// is covered or on another space is not being refreshed, and would otherwise
/// answer with whatever it last showed.
fn run(
    command: Command,
    shell: &WeakEntity<Shell>,
    window: &mut Window,
    cx: &mut App,
) -> Result<Value, String> {
    redraw(window, cx);
    match command {
        Command::Tree => Ok(json!(tree(window, cx)?)),
        Command::State => shell
            .read_with(cx, |shell, cx| shell.debug_state(cx))
            .map_err(|error| error.to_string()),
        Command::Key(keys) => {
            // Redrawn between presses: a key's meaning depends on the focus
            // and key contexts of the last frame, which the one before it may
            // have moved.
            let handled: Vec<bool> = keys
                .into_iter()
                .map(|key| {
                    let handled = window.dispatch_keystroke(key, cx);
                    redraw(window, cx);
                    handled
                })
                .collect();
            Ok(json!({ "handled": handled }))
        }
        Command::Click(target) => {
            let position = match target {
                Target::Point(x, y) => point(px(x), px(y)),
                Target::Id(id) => centre_of(&id, &tree(window, cx)?)?,
            };
            if !Bounds::new(Point::default(), window.viewport_size()).contains(&position) {
                return Err(format!("{position:?} is outside the window"));
            }
            click(position, window, cx);
            Ok(json!({ "x": f32::from(position.x), "y": f32::from(position.y) }))
        }
        Command::Screenshot(path) => {
            let image = window
                .render_to_image()
                .map_err(|error| error.to_string())?;
            image.save(&path).map_err(|error| error.to_string())?;
            Ok(json!({
                "path": path, "width": image.width(), "height": image.height(),
            }))
        }
    }
}

fn redraw(window: &mut Window, cx: &mut App) {
    window.refresh();
    window.draw(cx).clear(cx);
}

/// Press and release where the pointer would be, hover included.
fn click(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let modifiers = Modifiers::default();
    let button = MouseButton::Left;
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    redraw(window, cx);
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

/// One element of the accessibility tree.
#[derive(Debug, serde::Serialize)]
struct Node {
    /// What `click <id>` takes. Toolkit controls usually have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    focused: bool,
    /// `[x, y, width, height]`, in the coordinates `click <x> <y>` takes.
    bounds: [f64; 4],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    children: Vec<Node>,
}

/// Where to click for an id: the middle of the one element that has it.
fn centre_of(id: &str, nodes: &[Node]) -> Result<Point<Pixels>, String> {
    fn collect<'a>(id: &str, nodes: &'a [Node], found: &mut Vec<&'a Node>) {
        for node in nodes {
            if node.id.as_deref() == Some(id) {
                found.push(node);
            }
            collect(id, &node.children, found);
        }
    }
    let mut found = Vec::new();
    collect(id, nodes, &mut found);
    match found.as_slice() {
        [node] => {
            let [x, y, width, height] = node.bounds;
            Ok(point(
                px((x + width / 2.) as f32),
                px((y + height / 2.) as f32),
            ))
        }
        [] => Err(format!("no element has the id `{id}`")),
        many => Err(format!("{} elements have the id `{id}`", many.len())),
    }
}

#[cfg(not(target_os = "macos"))]
fn tree(_: &mut Window, _: &mut App) -> Result<Vec<Node>, String> {
    Err("the accessibility tree can only be read on macOS so far".into())
}

/// Read this window's tree the way an assistive client in this process would.
///
/// GPUI builds no tree until something asks for one, and its own JSON dump
/// carries no bounds. Asking AppKit does both: the first question switches the
/// tree on, and the redraw after it fills the tree in.
#[cfg(target_os = "macos")]
fn tree(window: &mut Window, cx: &mut App) -> Result<Vec<Node>, String> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSAccessibility, NSAccessibilityElement, NSApplication, NSWindow};
    use objc2_foundation::{NSArray, NSString};

    fn read(children: Option<Retained<NSArray>>, window: &NSWindow, height: f64) -> Vec<Node> {
        let Some(children) = children else {
            return Vec::new();
        };
        children
            .iter()
            .filter_map(|child| child.downcast::<NSAccessibilityElement>().ok())
            .map(|element| {
                // AppKit answers in screen coordinates measured from the
                // bottom; clicks are measured from the window's top.
                let frame = window.convertRectFromScreen(element.accessibilityFrame());
                Node {
                    id: element.accessibilityIdentifier().map(|id| id.to_string()),
                    role: element
                        .accessibilityRole()
                        .map_or_else(String::new, |role| role.to_string()),
                    label: element
                        .accessibilityTitle()
                        .or_else(|| element.accessibilityLabel())
                        .map(|label| label.to_string()),
                    value: element
                        .accessibilityValue()
                        .and_then(|value| value.downcast::<NSString>().ok())
                        .map(|value| value.to_string()),
                    focused: element.isAccessibilityFocused(),
                    bounds: [
                        frame.origin.x,
                        height - frame.origin.y - frame.size.height,
                        frame.size.width,
                        frame.size.height,
                    ],
                    children: read(element.accessibilityChildren(), window, height),
                }
            })
            .collect()
    }

    let main = MainThreadMarker::new().ok_or("not on the main thread")?;
    // Ginka opens exactly one window; panels AppKit adds have no GPUI view.
    let native = NSApplication::sharedApplication(main)
        .windows()
        .iter()
        .find(|native| native.canBecomeMainWindow())
        .ok_or("no window")?;
    let view = native.contentView().ok_or("the window has no content")?;
    if !window.is_a11y_active() {
        view.accessibilityChildren();
        redraw(window, cx);
    }
    Ok(read(
        view.accessibilityChildren(),
        &native,
        view.bounds().size.height,
    ))
}
