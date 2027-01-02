//! The terminal matcha draws on.
//!
//! matcha clears the screen and prints the whole frame on every change. Over
//! SSH that flickers and sends far more than changed, so this backend treats
//! the clear as a no-op and writes only the rows that differ from the last
//! frame. It also turns on what matcha's own backend does not: bracketed
//! paste, and a real cursor, which is where an input method draws its
//! candidates.

use matcha::crossterm::cursor::{Hide, MoveTo, Show};
use matcha::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use matcha::crossterm::style::Print;
use matcha::crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, DisableLineWrap, EnableLineWrap,
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
};
use matcha::crossterm::{Command, execute, queue, terminal};
use std::io::{Result, Write};
use std::sync::{Mutex, MutexGuard};

/// A frame: its rows, top to bottom, and where the cursor belongs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Frame {
    /// Styled rows, each no wider than the screen.
    pub rows: Vec<String>,
    /// Column and row, from zero. `None` hides the cursor.
    pub cursor: Option<(u16, u16)>,
}

impl Frame {
    /// The frame as matcha carries it.
    ///
    /// The cursor leads as the escape sequence that would move it: matcha
    /// passes escapes through unmeasured, and a frame in which only the
    /// cursor moved still compares as different and is drawn.
    pub fn encode(&self) -> String {
        let (column, row) = self.cursor.map_or((0, 0), |(x, y)| (x + 1, y + 1));
        format!("\x1b[{row};{column}H{}", self.rows.join("\n"))
    }

    fn decode(view: &str) -> Self {
        let (cursor, body) = view
            .strip_prefix("\x1b[")
            .and_then(|rest| rest.split_once('H'))
            .and_then(|(position, body)| {
                let (row, column) = position.split_once(';')?;
                Some(((column.parse().ok()?, row.parse().ok()?), body))
            })
            .unwrap_or(((0, 0), view));
        let (column, row): (u16, u16) = cursor;
        Self {
            // matcha pads every row; the clear before each makes that waste.
            rows: body
                .split("\r\n")
                .map(|row| row.trim_end_matches(' ').to_string())
                .collect(),
            cursor: (row > 0 && column > 0).then(|| (column - 1, row - 1)),
        }
    }
}

struct Inner<W> {
    out: W,
    size: (u16, u16),
    shown: Option<Vec<String>>,
}

/// A [`matcha::Termable`] that redraws only what changed.
pub struct Screen<W> {
    inner: Mutex<Inner<W>>,
    measure: fn() -> Result<(u16, u16)>,
}

impl Screen<std::io::Stdout> {
    /// The process's own terminal.
    pub fn stdout() -> Self {
        Self::new(std::io::stdout(), terminal::size)
    }
}

impl<W: Write> Screen<W> {
    fn new(out: W, measure: fn() -> Result<(u16, u16)>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                out,
                size: (0, 0),
                shown: None,
            }),
            measure,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<W>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write one command out. The lock is taken once, by name: `execute!`
    /// evaluates its writer more than once, so locking inside it deadlocks.
    fn send(&self, command: impl Command) -> Result<()> {
        let mut inner = self.lock();
        execute!(inner.out, command)
    }

    fn draw(&self, view: &str) -> Result<()> {
        let frame = Frame::decode(view);
        let size = (self.measure)()?;
        let mut inner = self.lock();
        // One write per frame: a half-drawn one should never cross the wire.
        let mut bytes = Vec::new();
        queue!(bytes, BeginSynchronizedUpdate, Hide)?;
        let previous = match inner.shown.take() {
            Some(previous) if inner.size == size && previous.len() == frame.rows.len() => previous,
            _ => {
                queue!(bytes, Clear(ClearType::All))?;
                vec![String::new(); frame.rows.len()]
            }
        };
        for (index, (row, before)) in frame.rows.iter().zip(&previous).enumerate() {
            if row != before {
                // Cleared before rather than after: after a full row the
                // cursor is still on its last cell, which would be erased.
                queue!(
                    bytes,
                    MoveTo(0, index as u16),
                    Clear(ClearType::UntilNewLine),
                    Print(row)
                )?;
            }
        }
        if let Some((column, row)) = frame.cursor {
            queue!(bytes, MoveTo(column, row), Show)?;
        }
        queue!(bytes, EndSynchronizedUpdate)?;
        inner.out.write_all(&bytes)?;
        inner.out.flush()?;
        inner.size = size;
        inner.shown = Some(frame.rows);
        Ok(())
    }
}

/// Put the terminal back after a panic, when matcha's own cleanup never runs.
pub fn restore() {
    let _ = terminal::disable_raw_mode();
    let _ = execute!(
        std::io::stdout(),
        EndSynchronizedUpdate,
        DisableBracketedPaste,
        EnableLineWrap,
        LeaveAlternateScreen,
        Show
    );
}

impl<W: Write> matcha::Termable for Screen<W> {
    fn size(&self) -> Result<(u16, u16)> {
        (self.measure)()
    }
    fn hide_cursor(&self) -> Result<()> {
        self.send(Hide)
    }
    fn show_cursor(&self) -> Result<()> {
        self.send(Show)
    }
    fn enable_raw_mode(&self) -> Result<()> {
        terminal::enable_raw_mode()?;
        self.send(EnableBracketedPaste)
    }
    fn disable_raw_mode(&self) -> Result<()> {
        terminal::disable_raw_mode()?;
        self.send(DisableBracketedPaste)
    }
    fn print(&self, view: &str) -> Result<()> {
        self.draw(view)
    }
    fn enter_alt_screen(&self) -> Result<()> {
        // A row the terminal measures wider than we do must not spill into
        // the next one.
        self.send(EnterAlternateScreen)?;
        self.send(DisableLineWrap)
    }
    fn leave_alt_screen(&self) -> Result<()> {
        self.send(EnableLineWrap)?;
        self.send(LeaveAlternateScreen)
    }
    // The mouse is left to the terminal, so text can still be selected.
    fn enable_mouse_capture(&self) -> Result<()> {
        Ok(())
    }
    fn disable_mouse_capture(&self) -> Result<()> {
        Ok(())
    }
    fn move_to_column(&self, _column: u16) -> Result<()> {
        Ok(())
    }
    fn move_to(&self, _x: u16, _y: u16) -> Result<()> {
        Ok(())
    }
    fn cursor_position(&self) -> Result<(u16, u16)> {
        Ok((0, 0))
    }
    // `print` decides what has to be cleared.
    fn clear_all(&self) -> Result<()> {
        Ok(())
    }
    fn clear_current_line(&self) -> Result<()> {
        Ok(())
    }
    fn clear_current_line_and_move_previous(&self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(screen: &Screen<Vec<u8>>, rows: &[&str], cursor: Option<(u16, u16)>) -> String {
        screen.lock().out.clear();
        let frame = Frame {
            rows: rows.iter().map(|row| row.to_string()).collect(),
            cursor,
        };
        let view = matcha::format(frame.encode(), (20, rows.len() as u16));
        screen.draw(&view).unwrap();
        String::from_utf8(screen.lock().out.clone()).unwrap()
    }

    #[test]
    fn only_changed_rows_are_written() {
        let screen = Screen::new(Vec::new(), || Ok((20, 3)));
        let first = drawn(&screen, &["one", "two", "three"], None);
        assert!(first.contains("\x1b[2J") && first.contains("two"));

        let second = drawn(&screen, &["one", "TWO", "three"], None);
        assert!(second.contains("TWO"));
        assert!(!second.contains("one") && !second.contains("three"));
        assert!(!second.contains("\x1b[2J"), "the screen is not cleared");
    }

    #[test]
    fn the_cursor_survives_the_trip_through_matcha() {
        let screen = Screen::new(Vec::new(), || Ok((20, 2)));
        drawn(&screen, &["a", "b"], Some((3, 1)));
        let moved = drawn(&screen, &["a", "b"], Some((4, 1)));
        assert!(moved.contains("\x1b[2;5H\x1b[?25h"), "{moved:?}");
        let hidden = drawn(&screen, &["a", "b"], None);
        assert!(!hidden.contains("\x1b[?25h"));
    }

    #[test]
    fn taking_over_the_terminal_does_not_lock_itself_out() {
        use matcha::Termable as _;
        let screen = Screen::new(Vec::new(), || Ok((20, 1)));
        screen.hide_cursor().unwrap();
        screen.enter_alt_screen().unwrap();
        screen.leave_alt_screen().unwrap();
        screen.show_cursor().unwrap();
        let out = String::from_utf8(screen.lock().out.clone()).unwrap();
        assert!(out.contains("\x1b[?1049h") && out.ends_with("\x1b[?25h"));
    }

    #[test]
    fn a_full_row_keeps_its_last_cell() {
        let screen = Screen::new(Vec::new(), || Ok((20, 1)));
        let full = "x".repeat(20);
        let out = drawn(&screen, &[&full], None);
        let (_, after) = out.split_once(&full).unwrap();
        assert!(!after.contains("\x1b[K"));
    }
}
