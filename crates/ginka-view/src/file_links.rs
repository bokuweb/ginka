//! Recognizing workspace file locations in text.
//!
//! Shared by the terminal and the transcript, so one rule decides what may
//! become a link: a path that stays inside the daemon-host worktree.

use std::ops::Range;
use std::path::{Component, Path, PathBuf};

/// A workspace file location recognized in one terminal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalFileLink {
    /// Character columns occupied by the clickable text in the rendered row.
    pub columns: Range<usize>,
    /// Slash-separated path relative to the workspace root.
    pub path: String,
    /// One-based line number, when the terminal printed one.
    pub line: Option<u32>,
    /// One-based column number, when the terminal printed one.
    pub column: Option<u32>,
}

impl TerminalFileLink {
    /// Convert the printed one-based position into an editor selection.
    pub fn selection_range(&self) -> Option<lsp_types::Range> {
        let line = self.line?.saturating_sub(1);
        let character = self.column.unwrap_or(1).saturating_sub(1);
        Some(lsp_types::Range::new(
            lsp_types::Position::new(line, character),
            lsp_types::Position::new(line, character.saturating_add(1)),
        ))
    }
}

/// Find safe workspace file locations in a row of terminal text.
///
/// Absolute paths are accepted only beneath `worktree`; relative paths may
/// not contain a parent component. The conservative filename check avoids
/// turning ordinary shell words and URLs into misleading links.
pub fn file_links(line: &str, worktree: &Path, others: &[PathBuf]) -> Vec<TerminalFileLink> {
    let characters = line.chars().collect::<Vec<_>>();
    let mut links = Vec::new();
    let mut cursor = 0;
    while cursor < characters.len() {
        while cursor < characters.len() && characters[cursor].is_whitespace() {
            cursor += 1;
        }
        let token_start = cursor;
        while cursor < characters.len() && !characters[cursor].is_whitespace() {
            cursor += 1;
        }
        let token_end = cursor;
        if token_start == token_end {
            continue;
        }

        let mut start = token_start;
        let mut end = token_end;
        while start < end && matches!(characters[start], '(' | '[' | '{' | '<' | '"' | '\'' | '`') {
            start += 1;
        }
        while start < end
            && matches!(
                characters[end - 1],
                ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';' | '.'
            )
        {
            end -= 1;
        }
        if start == end {
            continue;
        }

        let candidate = characters[start..end].iter().collect::<String>();
        if let Some((path, line, column)) = parse_file_location(&candidate, worktree, others) {
            links.push(TerminalFileLink {
                columns: start..end,
                path,
                line,
                column,
            });
        }
    }
    links
}

fn parse_file_location(
    candidate: &str,
    worktree: &Path,
    others: &[PathBuf],
) -> Option<(String, Option<u32>, Option<u32>)> {
    if candidate.contains("://") {
        return None;
    }
    let (without_last, last) = numeric_suffix(candidate);
    let (raw_path, line, column) = match (without_last, last) {
        (Some(without_last), Some(last)) => {
            let (without_line, previous) = numeric_suffix(without_last);
            match (without_line, previous) {
                (Some(path), Some(line)) => (path, Some(line), Some(last)),
                _ => (without_last, Some(last), None),
            }
        }
        _ => (candidate, None, None),
    };
    if line == Some(0) || column == Some(0) {
        return None;
    }

    let raw_path = Path::new(raw_path);
    // A file of another repository keeps its whole path, which says whose.
    let (root, relative) = if raw_path.is_absolute() {
        match raw_path.strip_prefix(worktree) {
            Ok(relative) => (None, relative),
            Err(_) => others.iter().find_map(|root| {
                let relative = raw_path.strip_prefix(root).ok()?;
                Some((Some(root), relative))
            })?,
        }
    } else {
        (None, raw_path)
    };
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    let filename = parts.last()?;
    if parts.len() == 1 && line.is_none() && !standalone_filename(filename) {
        return None;
    }
    let path = parts.join("/");
    let path = match root {
        Some(root) => root.join(path).to_string_lossy().into_owned(),
        None => path,
    };
    Some((path, line, column))
}

fn standalone_filename(filename: &str) -> bool {
    if matches!(
        filename.to_ascii_lowercase().as_str(),
        "makefile" | "dockerfile" | "justfile" | "gemfile" | "rakefile" | "license"
    ) {
        return true;
    }
    let Some((_, extension)) = filename.rsplit_once('.') else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "rs" | "toml"
            | "md"
            | "json"
            | "yml"
            | "yaml"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "css"
            | "scss"
            | "html"
            | "htm"
            | "sh"
            | "zsh"
            | "bash"
            | "fish"
            | "sql"
            | "rb"
            | "php"
            | "swift"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "vue"
            | "svelte"
            | "lock"
            | "txt"
            | "xml"
            | "proto"
    )
}

fn numeric_suffix(value: &str) -> (Option<&str>, Option<u32>) {
    let Some((before, suffix)) = value.rsplit_once(':') else {
        return (None, None);
    };
    match suffix.parse::<u32>() {
        Ok(number) => (Some(before), Some(number)),
        Err(_) => (None, None),
    }
}
