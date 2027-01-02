//! Naming a file of another of the workspace's repositories, by `@name:path`.
//!
//! An agent works in the workspace's own repository, where `@src/main.rs`
//! already means something to it. A file of another one is somewhere else in
//! every workspace, so a prompt names the repository and the path is filled in
//! for the workspace it is sent in. Only the agent sees that: the transcript
//! keeps what was typed.

use std::path::{Component, Path, PathBuf};

/// `prompt` with each `@name:path`, or `@"name:path"` for one with spaces,
/// made the path of that file. What names nothing that is there is left as it
/// is.
pub fn expand(prompt: &str, repositories: &[(String, PathBuf)]) -> String {
    let mut sent = String::with_capacity(prompt.len());
    let mut copied = 0;
    for (at, _) in prompt.match_indices('@') {
        let starts_a_word = prompt[..at]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_whitespace() || "([{\"'「（、。".contains(before));
        if at < copied || !starts_a_word {
            continue;
        }
        if let Some((length, path)) = named(&prompt[at + 1..], repositories) {
            sent.push_str(&prompt[copied..at]);
            let path = path.to_string_lossy();
            sent.push_str(&match path.contains(char::is_whitespace) {
                true => format!("@\"{path}\""),
                false => format!("@{path}"),
            });
            copied = at + 1 + length;
        }
    }
    sent.push_str(&prompt[copied..]);
    sent
}

/// The file `text` starts by naming, and how much of `text` names it.
fn named(text: &str, repositories: &[(String, PathBuf)]) -> Option<(usize, PathBuf)> {
    if let Some(quoted) = text.strip_prefix('"') {
        let inside = &quoted[..quoted.find('"')?];
        return Some((inside.len() + 2, find(inside, repositories)?));
    }
    let mut word = &text[..text.find(char::is_whitespace).unwrap_or(text.len())];
    // What follows the path belongs to the sentence, unless the file has it.
    loop {
        if let Some(path) = find(word, repositories) {
            return Some((word.len(), path));
        }
        word = &word[..word.char_indices().next_back()?.0];
        if !word.contains(':') {
            return None;
        }
    }
}

fn find(word: &str, repositories: &[(String, PathBuf)]) -> Option<PathBuf> {
    let (name, path) = word.split_once(':')?;
    let inside = Path::new(path)
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if path.is_empty() || !inside {
        return None;
    }
    let (_, root) = repositories.iter().find(|(known, _)| known == name)?;
    let path = root.join(path);
    path.exists().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_file_becomes_its_path_in_this_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("api");
        std::fs::create_dir_all(root.join("src")).unwrap();
        for file in ["src/lib.rs", "my notes.md"] {
            std::fs::write(root.join(file), "").unwrap();
        }
        std::fs::write(dir.path().join("secret"), "").unwrap();
        let repositories = [("api".to_string(), root.clone())];
        let root = root.display();

        assert_eq!(
            expand("See @api:src/lib.rs, and (@api:src).", &repositories),
            format!("See @{root}/src/lib.rs, and (@{root}/src).")
        );
        assert_eq!(
            expand(
                "@api:src/lib.rs。次に @\"api:my notes.md\" も",
                &repositories
            ),
            format!("@{root}/src/lib.rs。次に @\"{root}/my notes.md\" も")
        );
        for left in [
            "@src/main.rs",
            "@api:gone.rs",
            "@web:src/lib.rs",
            "@api:../secret",
            "me@api:src/lib.rs",
            "@api:",
            "@\"api:src",
            "@",
        ] {
            assert_eq!(expand(left, &repositories), left);
        }
    }

    #[test]
    fn a_path_with_spaces_is_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Application Support");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        assert_eq!(
            expand("@api:a.rs", &[("api".into(), root.clone())]),
            format!("@\"{}/a.rs\"", root.display())
        );
    }
}
