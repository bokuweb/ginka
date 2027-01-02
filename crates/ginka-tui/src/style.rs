//! What each kind of text looks like.
//!
//! The palette is the terminal's own sixteen colours, chosen by meaning, so
//! the reader's theme decides the actual shades (`docs/ui.md` § Terminal
//! client). Colour never carries meaning alone: every state also has a glyph
//! or a word, and `NO_COLOR` leaves only weight.

use std::sync::OnceLock;

/// A role text plays on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Ordinary prose.
    Plain,
    /// Headings and titles.
    Strong,
    /// Secondary detail: reasoning, tool output, hints.
    Muted,
    /// What the reader is being pointed at.
    Accent,
    /// Finished well.
    Success,
    /// Waiting on the reader.
    Warning,
    /// Failed.
    Error,
    /// The selected row.
    Selected,
}

fn colourless() -> bool {
    static COLOURLESS: OnceLock<bool> = OnceLock::new();
    *COLOURLESS.get_or_init(|| std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()))
}

/// Wrap `text` in the escape sequences for `style`.
pub fn paint(style: Style, text: &str) -> String {
    let code = match style {
        Style::Plain => return text.to_string(),
        Style::Strong => "1",
        Style::Muted => "2",
        Style::Selected => "7",
        _ if colourless() => "1",
        Style::Accent => "36",
        Style::Success => "32",
        Style::Warning => "33",
        Style::Error => "31",
    };
    if text.is_empty() {
        return String::new();
    }
    format!("\x1b[{code}m{text}\x1b[0m")
}
