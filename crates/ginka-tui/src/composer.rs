//! The input box: an editable draft and where its cursor is.

use crate::text::{sanitize, width};
use unicode_segmentation::UnicodeSegmentation;

/// A multi-line draft.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    text: String,
    /// Byte offset, always on a grapheme boundary.
    cursor: usize,
}

impl Composer {
    /// What has been typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Empty the draft and return what it held.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// Insert at the cursor. Used for keys and pastes alike, so a paste's
    /// carriage returns become newlines and its escapes are dropped.
    pub fn insert(&mut self, text: &str) {
        let text = sanitize(&text.replace("\r\n", "\n").replace('\r', "\n"));
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..]
            .graphemes(true)
            .next()
            .map_or(self.cursor, |grapheme| self.cursor + grapheme.len())
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |at| self.cursor + at)
    }

    /// Move one character left.
    pub fn left(&mut self) {
        self.cursor = self.previous();
    }

    /// Move one character right.
    pub fn right(&mut self) {
        self.cursor = self.next();
    }

    /// Move to the start of the line.
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    /// Move to the end of the line.
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    /// Move to the line above, keeping the column where it can be kept.
    pub fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = width(&self.text[start..self.cursor]);
            self.cursor = start - 1;
            self.seek(self.line_start(), column);
        }
    }

    /// Move to the line below, keeping the column where it can be kept.
    pub fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = width(&self.text[self.line_start()..self.cursor]);
            self.seek(end + 1, column);
        }
    }

    fn seek(&mut self, start: usize, column: usize) {
        self.cursor = start;
        while self.cursor < self.line_end() && width(&self.text[start..self.next()]) <= column {
            self.cursor = self.next();
        }
    }

    /// Delete the character before the cursor.
    pub fn backspace(&mut self) {
        self.delete_from(self.previous());
    }

    /// Delete the character under the cursor.
    pub fn delete(&mut self) {
        self.text.replace_range(self.cursor..self.next(), "");
    }

    /// Delete back to the start of the word.
    pub fn delete_word(&mut self) {
        let before = self.text[..self.cursor].trim_end();
        let start = before
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace())
            .map_or(0, |(at, character)| at + character.len_utf8());
        self.delete_from(start);
    }

    /// Delete back to the start of the line.
    pub fn delete_to_start(&mut self) {
        self.delete_from(self.line_start());
    }

    /// Delete forward to the end of the line.
    pub fn delete_to_end(&mut self) {
        self.text.replace_range(self.cursor..self.line_end(), "");
    }

    fn delete_from(&mut self, start: usize) {
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// The draft broken into rows of `limit` cells, and the cursor's column
    /// and row among them.
    pub fn layout(&self, limit: usize) -> (Vec<String>, (usize, usize)) {
        let limit = limit.max(2);
        let mut rows = vec![String::new()];
        let mut column = 0;
        let mut cursor = (0, 0);
        for (at, grapheme) in self.text.grapheme_indices(true) {
            let cells = width(grapheme);
            if grapheme != "\n" && column + cells > limit {
                rows.push(String::new());
                column = 0;
            }
            if at == self.cursor {
                cursor = (column, rows.len() - 1);
            }
            if grapheme == "\n" {
                rows.push(String::new());
                column = 0;
            } else {
                rows.last_mut().expect("there is a row").push_str(grapheme);
                column += cells;
            }
        }
        if self.cursor == self.text.len() {
            cursor = (column, rows.len() - 1);
        }
        // A cursor past the last cell has nowhere to be drawn.
        if cursor.0 >= limit {
            if cursor.1 + 1 == rows.len() {
                rows.push(String::new());
            }
            cursor = (0, cursor.1 + 1);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composer(text: &str) -> Composer {
        let mut composer = Composer::default();
        composer.insert(text);
        composer
    }

    #[test]
    fn a_paste_keeps_its_lines_and_loses_its_escapes() {
        assert_eq!(composer("a\r\nb\rc\x1b[2J").text(), "a\nb\nc");
    }

    #[test]
    fn editing_moves_by_whole_characters() {
        let mut draft = composer("日本👨‍👩‍👧");
        draft.backspace();
        assert_eq!(draft.text(), "日本");
        draft.left();
        draft.insert("x");
        assert_eq!(draft.text(), "日x本");
        draft.delete();
        assert_eq!(draft.text(), "日x");
    }

    #[test]
    fn up_and_down_keep_the_column() {
        let mut draft = composer("abcd\nx\nefgh");
        draft.left();
        draft.up();
        draft.insert("1");
        assert_eq!(draft.text(), "abcd\nx1\nefgh");
        draft.down();
        draft.insert("2");
        assert_eq!(draft.text(), "abcd\nx1\nef2gh");
    }

    #[test]
    fn words_and_lines_are_deleted() {
        let mut draft = composer("one\ntwo three ");
        draft.delete_word();
        assert_eq!(draft.text(), "one\ntwo ");
        draft.delete_to_start();
        assert_eq!(draft.text(), "one\n");
    }

    #[test]
    fn the_cursor_is_placed_by_cells() {
        assert_eq!(composer("日本").layout(10).1, (4, 0));
        // Exactly full: the cursor goes to the start of a fresh row.
        let (rows, cursor) = composer("abcd").layout(4);
        assert_eq!((rows.len(), cursor), (2, (0, 1)));
        let (rows, cursor) = composer("a\nb").layout(4);
        assert_eq!((rows.len(), cursor), (2, (1, 1)));
    }
}
