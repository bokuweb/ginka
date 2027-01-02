//! The command language of the development-only UI debug socket.
//!
//! One line in, one JSON line out (`docs/ui-debug.md`). Only the parsing and
//! the reply shape live here, where they can be tested; the app crate owns the
//! socket and the window, behind its `ui-debug` feature.

use gpui::StatefulInteractiveElement as _;
use gpui::{InteractiveElement, Keystroke, Role, SharedString, Stateful};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The environment variable that must be `1` for a `ui-debug` build to listen.
pub const ENABLE_ENV: &str = "GINKA_UI_DEBUG";

/// The socket's file name inside `GINKA_HOME`.
pub const SOCKET_FILE: &str = "ui-debug.sock";

/// What a click is aimed at.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// An element's accessibility id, as `tree` prints it.
    Id(String),
    /// A point in the window, in logical pixels from its top left.
    Point(f32, f32),
}

/// One request on the debug socket.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// The accessibility tree, with each element's bounds.
    Tree,
    /// The window's own view state.
    State,
    /// Keystrokes in GPUI's notation, pressed in order.
    Key(Vec<Keystroke>),
    /// A left click.
    Click(Target),
    /// Write the window's current frame to this absolute `.png` path.
    Screenshot(PathBuf),
}

impl Command {
    /// Read one line.
    ///
    /// # Errors
    ///
    /// Says what was wrong in words meant for whoever typed the line. Nothing
    /// is run from a line that only half parses.
    pub fn parse(line: &str) -> Result<Self, String> {
        let line = line.trim();
        let (verb, rest) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(verb, rest)| (verb, rest.trim()));
        match (verb, rest) {
            ("tree", "") => Ok(Self::Tree),
            ("state", "") => Ok(Self::State),
            ("tree" | "state", _) => Err(format!("`{verb}` takes no argument")),
            ("key", "") => Err("usage: key <keystroke>...".into()),
            ("key", keys) => keys
                .split_whitespace()
                .map(parse_key)
                .collect::<Result<_, _>>()
                .map(Self::Key),
            ("click", "") => Err("usage: click <id> | click <x> <y>".into()),
            ("click", target) => Ok(Self::Click(parse_target(target))),
            ("screenshot", path) if PathBuf::from(path).is_absolute() => {
                Ok(Self::Screenshot(path.into()))
            }
            // The app's working directory is not the caller's.
            ("screenshot", _) => Err("usage: screenshot </absolute/path.png>".into()),
            _ => Err(format!(
                "unknown command `{verb}`; expected tree, state, key, click or screenshot"
            )),
        }
    }
}

/// GPUI reads `cmd-` as a chord on a key with no name. Nothing is bound to
/// that, so pressing it would report success for a typing mistake.
fn parse_key(text: &str) -> Result<Keystroke, String> {
    match Keystroke::parse(text) {
        Ok(key) if key.key.is_empty() => Err(format!("`{text}` names no key")),
        Ok(key) => Ok(key),
        Err(error) => Err(error.to_string()),
    }
}

/// Two finite numbers are a point; anything else is an id, spaces and all,
/// because ids carry names the user chose.
fn parse_target(text: &str) -> Target {
    let numbers: Option<Vec<f32>> = text
        .split_whitespace()
        .map(|part| part.parse().ok().filter(|number: &f32| number.is_finite()))
        .collect();
    match numbers.as_deref() {
        Some([x, y]) => Target::Point(*x, *y),
        _ => Target::Id(text.to_string()),
    }
}

/// One reply line, newline included.
pub fn reply(result: Result<Value, String>) -> String {
    let value = match result {
        Ok(result) => json!({ "ok": true, "result": result }),
        Err(error) => json!({ "ok": false, "error": error }),
    };
    format!("{value}\n")
}

/// Names a hand-built control for assistive technology and the debug socket.
pub trait Named: InteractiveElement + Sized {
    /// Give the element an id, a role and a label in one step.
    ///
    /// GPUI leaves an element out of the accessibility tree unless it has both
    /// an id and a role. `id` is also what `click <id>` addresses, so it must
    /// be unique in the window and must not depend on the language.
    fn named(
        self,
        id: impl Into<SharedString>,
        role: Role,
        label: impl Into<SharedString>,
    ) -> Stateful<Self>
    where
        Stateful<Self>: gpui::StatefulInteractiveElement,
    {
        let id = id.into();
        self.id(id.clone())
            .role(role)
            .accessibility_id(id)
            .aria_label(label)
    }
}

impl<E: InteractiveElement> Named for E {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_commands_refuse_arguments() {
        assert_eq!(Command::parse(" tree \n"), Ok(Command::Tree));
        assert_eq!(Command::parse("state"), Ok(Command::State));
        assert!(Command::parse("tree please").is_err());
        assert!(Command::parse("").is_err());
        assert!(Command::parse("eval 1").is_err());
    }

    #[test]
    fn keys_are_pressed_in_order_or_not_at_all() {
        let Ok(Command::Key(keys)) = Command::parse("key cmd-k h i") else {
            panic!("expected keys");
        };
        assert_eq!(keys.len(), 3);
        assert!(keys[0].modifiers.platform);
        assert_eq!(keys[2].key, "i");
        assert!(Command::parse("key").is_err());
        assert!(Command::parse("key h cmd-").is_err());
        assert!(Command::parse("key h hyper-x").is_err());
        assert!(Command::parse("key cmd--").is_ok());
    }

    #[test]
    fn a_click_is_a_point_only_when_it_is_two_numbers() {
        let click = |text: &str| Command::parse(text).unwrap();
        assert_eq!(
            click("click 10 20.5"),
            Command::Click(Target::Point(10., 20.5))
        );
        for id in ["new-chat", "project:my app", "10", "NaN 3"] {
            assert_eq!(
                click(&format!("click {id}")),
                Command::Click(Target::Id(id.into()))
            );
        }
        assert!(Command::parse("click").is_err());
    }

    #[test]
    fn a_screenshot_needs_an_absolute_path() {
        assert_eq!(
            Command::parse("screenshot /tmp/a b.png"),
            Ok(Command::Screenshot("/tmp/a b.png".into()))
        );
        assert!(Command::parse("screenshot shot.png").is_err());
        assert!(Command::parse("screenshot").is_err());
    }

    #[test]
    fn a_reply_is_always_one_line() {
        let line = reply(Ok(json!({ "text": "a\nb" })));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(reply(Err("no".into())).contains("\"ok\":false"));
    }
}
