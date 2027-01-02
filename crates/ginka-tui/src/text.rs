//! Measuring, wrapping and cleaning text for a grid of cells.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How many cells `text` occupies. It must hold no escape sequences.
pub fn width(text: &str) -> usize {
    text.graphemes(true).map(UnicodeWidthStr::width).sum()
}

/// Strip everything that could drive the terminal rather than be read.
///
/// Transcripts hold whatever an agent, a tool or a web page produced. Printed
/// raw, an escape sequence in there could move the cursor, rewrite the screen
/// or set the clipboard, so escapes, control characters and bidirectional
/// overrides are all removed. Newlines survive, and a tab becomes spaces.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\x1b' => match chars.next() {
                // CSI: parameters, then one final byte.
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC, DCS, SOS, PM, APC: a string up to BEL or ST. An
                // unterminated one ends at the line, so it cannot swallow
                // the rest of the message.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(next) = chars.next_if(|next| *next != '\n') {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                Some('\n') => out.push('\n'),
                _ => {}
            },
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            character if character.is_control() => {}
            character => out.push(character),
        }
    }
    out
}

/// Break `text` into rows of at most `limit` cells.
///
/// Breaks after a space where there is one, and between wide characters, which
/// Japanese needs because it has no spaces. A word longer than a row is cut.
pub fn wrap(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(1);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut row_width = 0;
        // Byte offset in `row` where it may be broken.
        let mut opportunity = 0;
        for grapheme in line.graphemes(true) {
            let cells = grapheme.width();
            if cells == 2 {
                opportunity = row.len();
            }
            if row_width + cells > limit && !row.is_empty() {
                if grapheme == " " {
                    rows.push(std::mem::take(&mut row));
                    row_width = 0;
                    opportunity = 0;
                    continue;
                }
                let at = if opportunity == 0 {
                    row.len()
                } else {
                    opportunity
                };
                let rest = row.split_off(at);
                rows.push(row.trim_end().to_string());
                row_width = width(&rest);
                row = rest;
                opportunity = 0;
            }
            row.push_str(grapheme);
            row_width += cells;
            if grapheme == " " || cells == 2 {
                opportunity = row.len();
            }
        }
        rows.push(row);
    }
    rows
}

/// One line of at most `limit` cells, ending in `…` when something was cut.
pub fn truncate(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&line, limit)
}

/// Like [`truncate`], keeping the spacing of a single line as it is.
pub fn cut(line: &str, limit: usize) -> String {
    if width(line) <= limit {
        return line.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for grapheme in line.graphemes(true) {
        let cells = grapheme.width();
        if used + cells + 1 > limit {
            break;
        }
        out.push_str(grapheme);
        used += cells;
    }
    if limit > 0 {
        out.push('…');
    }
    out
}

/// `text` followed by enough spaces to fill `cells`.
pub fn pad(text: &str, cells: usize) -> String {
    format!("{text}{}", " ".repeat(cells.saturating_sub(width(text))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_cannot_drive_the_terminal() {
        assert_eq!(sanitize("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(sanitize("a\x1b]52;c;c2VjcmV0\x07b"), "ab");
        assert_eq!(sanitize("a\x1b]0;title\x1b\\b"), "ab");
        assert_eq!(sanitize("a\x1b]0;open\nnext"), "a\nnext");
        assert_eq!(sanitize("one\r\n\ttwo\x07\u{9b}"), "one\n    two");
        assert_eq!(sanitize("a\u{202e}b"), "ab");
    }

    #[test]
    fn words_stay_whole_and_long_ones_are_cut() {
        assert_eq!(wrap("one two three", 8), ["one two", "three"]);
        assert_eq!(wrap("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap("a\n\nb", 5), ["a", "", "b"]);
    }

    #[test]
    fn japanese_wraps_by_cells_not_characters() {
        assert_eq!(wrap("日本語の文章", 5), ["日本", "語の", "文章"]);
        for limit in 2..20 {
            for row in wrap("ginkaは日本語 and English を混ぜます", limit) {
                assert!(width(&row) <= limit, "{row:?} is wider than {limit}");
            }
        }
    }

    #[test]
    fn a_cut_line_says_so_and_fits() {
        assert_eq!(truncate("hello\nworld", 20), "hello world");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語", 4), "日…");
        assert_eq!(truncate("x", 0), "");
    }
}
