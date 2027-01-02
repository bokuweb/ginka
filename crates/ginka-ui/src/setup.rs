//! What the setup dialog does with a repository's setup.

use ginka_protocol::WorkspaceId;
use ginka_protocol::model::FolderSetup;

/// What submitting a repository's setup does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    /// The file stays as it is, and its commands may run.
    Allow,
    /// The file is written, and its commands may run.
    Save,
    /// There is nothing to do.
    Nothing,
}

/// What submitting does, given the file as it was shown and the fields as
/// they are now.
pub fn submit(shown: &FolderSetup, copy: &str, commands: &str) -> Submit {
    if shown.problem.is_some() {
        Submit::Nothing
    } else if lines(copy) != shown.copy || lines(commands) != lines(&shown.commands.join("\n")) {
        Submit::Save
    } else if !shown.allowed || !shown.waiting.is_empty() {
        Submit::Allow
    } else {
        Submit::Nothing
    }
}

/// A field with one entry on each line, as the entries.
pub fn lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// The setups a workspace waits for.
pub fn awaited<'a>(
    setups: &'a [FolderSetup],
    workspace: &'a WorkspaceId,
) -> impl Iterator<Item = &'a FolderSetup> {
    setups
        .iter()
        .filter(move |setup| setup.waiting.contains(workspace))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(commands: &[&str], allowed: bool) -> FolderSetup {
        FolderSetup {
            folder: "/work/shop".into(),
            copy: vec![".env".into()],
            commands: commands.iter().map(|line| line.to_string()).collect(),
            allowed,
            problem: None,
            waiting: Vec::new(),
        }
    }

    #[test]
    fn commands_shown_unchanged_are_allowed_and_changed_ones_saved() {
        let asked = setup(&["pnpm install", "pnpm build"], false);
        let typed = "pnpm install\npnpm build";
        assert_eq!(submit(&asked, ".env", typed), Submit::Allow);
        assert_eq!(submit(&asked, ".env\n\n", typed), Submit::Allow);
        assert_eq!(submit(&asked, ".env", "pnpm install"), Submit::Save);
        assert_eq!(submit(&asked, "", typed), Submit::Save);
        // One entry may hold several lines; showing it does not change it.
        let several = setup(&["cd web\n  pnpm install"], false);
        assert_eq!(
            submit(&several, ".env", "cd web\n  pnpm install"),
            Submit::Allow
        );
    }

    #[test]
    fn what_is_allowed_is_only_run_where_it_is_waited_for() {
        let mut known = setup(&["pnpm install"], true);
        assert_eq!(submit(&known, ".env", "pnpm install"), Submit::Nothing);
        let workspace = WorkspaceId("shop/cart".into());
        known.waiting.push(workspace.clone());
        assert_eq!(submit(&known, ".env", "pnpm install"), Submit::Allow);
        assert_eq!(awaited(&[known.clone()], &workspace).count(), 1);
        assert_eq!(
            awaited(&[known.clone()], &WorkspaceId("shop/b".into())).count(),
            0
        );
        known.problem = Some("reading it".into());
        assert_eq!(submit(&known, "", "x"), Submit::Nothing);
    }
}
