//! Whether a worktree's folder can go without anything being lost.
//!
//! Removing one leaves its branch and its conversations, so what has to be
//! known is that nothing stands only in the folder: changes, files git was
//! told to ignore, or an operation halfway. Commits that are on no remote and
//! not merged hold a folder back too, although the branch would keep them: a
//! branch nobody sees is easily forgotten. Whatever is in doubt stays.

use crate::git;
use anyhow::Result;
use std::path::Path;

/// Ignored directories a build or an install makes again. Anything that
/// marks itself a cache (`CACHEDIR.TAG`) counts as well.
const MADE_AGAIN: [&str; 24] = [
    "node_modules",
    "bower_components",
    "target",
    "build",
    "_build",
    ".build",
    "dist",
    "coverage",
    "venv",
    ".venv",
    ".tox",
    ".eggs",
    "__pycache__",
    ".cache",
    ".parcel-cache",
    ".turbo",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".gradle",
    ".dart_tool",
    ".terraform",
    "Pods",
    "DerivedData",
];

/// The signature a cache directory's tag file opens with.
const CACHE_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// How many files are compared with the project's checkout before a directory
/// is taken to hold something of its own.
const COMPARED_AT_MOST: usize = 2_000;

/// Why the folder of `worktree` has to stay, or `None` when everything in it
/// is somewhere else too. `checkout` is the project's own one.
pub fn kept_because(
    checkout: &Path,
    worktree: &Path,
    default_branch: &str,
) -> Result<Option<String>> {
    let listed = git::list_worktrees(checkout)?;
    let Some(entry) = listed.iter().find(|entry| entry.path == worktree) else {
        return Ok(Some("git does not list it as a worktree".into()));
    };
    if entry.locked {
        return Ok(Some("the worktree is locked".into()));
    }
    let Some(branch) = entry.branch.as_deref() else {
        return Ok(Some("no branch is checked out".into()));
    };
    if let Some(nested) = listed
        .iter()
        .find(|other| other.path != worktree && other.path.starts_with(worktree))
    {
        return Ok(Some(format!(
            "another worktree is inside it: {}",
            nested.path.display()
        )));
    }
    if let Some(operation) = git::operation_in_progress(worktree)? {
        return Ok(Some(format!("a {operation} is in progress")));
    }
    let files = git::loose_files(worktree)?;
    if let Some(path) = files.changed.first() {
        return Ok(Some(format!("uncommitted changes: {path}")));
    }
    if let Some(path) = files
        .ignored
        .iter()
        .find(|path| !dispensable(checkout, worktree, path))
    {
        return Ok(Some(format!(
            "an ignored file that is nowhere else: {path}"
        )));
    }
    if !git::is_pushed_or_merged(worktree, branch, default_branch)? {
        return Ok(Some("commits that are neither pushed nor merged".into()));
    }
    Ok(None)
}

/// Whether an ignored path is made again by a build, or is in the project's
/// checkout just the same.
fn dispensable(checkout: &Path, worktree: &Path, path: &str) -> bool {
    let relative = Path::new(path.trim_end_matches('/'));
    let here = worktree.join(relative);
    let Ok(kind) = here.symlink_metadata() else {
        return false;
    };
    // Removing a link removes nothing it leads to.
    if kind.is_symlink() {
        return true;
    }
    let name = relative.file_name().unwrap_or_default().to_string_lossy();
    if kind.is_dir() {
        if MADE_AGAIN.contains(&name.as_ref()) {
            return true;
        }
        if std::fs::read(here.join("CACHEDIR.TAG")).is_ok_and(|tag| tag.starts_with(CACHE_TAG)) {
            return true;
        }
    } else if name == ".DS_Store" || name.ends_with(".pyc") {
        return true;
    }
    same(
        &here,
        &checkout.join(relative),
        &mut COMPARED_AT_MOST.clone(),
    )
}

/// Whether everything at `here` is at `there` with the same content, looking
/// at no more than `left` entries.
fn same(here: &Path, there: &Path, left: &mut usize) -> bool {
    if *left == 0 {
        return false;
    }
    *left -= 1;
    let (Ok(a), Ok(b)) = (here.symlink_metadata(), there.symlink_metadata()) else {
        return false;
    };
    if a.is_symlink() {
        return true;
    }
    if a.is_dir() && b.is_dir() {
        let Ok(entries) = std::fs::read_dir(here) else {
            return false;
        };
        return entries.into_iter().all(|entry| {
            entry.is_ok_and(|entry| same(&entry.path(), &there.join(entry.file_name()), left))
        });
    }
    a.is_file()
        && b.is_file()
        && a.len() == b.len()
        && matches!((std::fs::read(here), std::fs::read(there)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    fn run(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git is available");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A project with a worktree on `topic`, whose one commit is pushed.
    struct Place {
        _dir: tempfile::TempDir,
        checkout: PathBuf,
        worktree: PathBuf,
    }

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let (remote, checkout) = (root.join("remote.git"), root.join("comet"));
            std::fs::create_dir_all(&checkout).unwrap();
            run(&root, &["init", "-q", "--bare", "remote.git"]);
            run(&checkout, &["init", "-q", "--initial-branch=main"]);
            write(
                checkout.join(".gitignore"),
                "node_modules/\ndata/\n.env\n*.log\ncached/\n",
            );
            write(checkout.join("a.txt"), "one\n");
            run(&checkout, &["add", "."]);
            run(&checkout, &["commit", "-qm", "first"]);
            run(
                &checkout,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            run(&checkout, &["push", "-q", "origin", "main"]);
            let worktree = root.join("topic");
            run(
                &checkout,
                &[
                    "worktree",
                    "add",
                    "-qb",
                    "topic",
                    worktree.to_str().unwrap(),
                ],
            );
            let place = Self {
                _dir: dir,
                checkout,
                worktree,
            };
            place.commit("b.txt");
            run(&place.worktree, &["push", "-q", "origin", "topic"]);
            place
        }

        fn commit(&self, file: &str) {
            write(self.worktree.join(file), "new\n");
            run(&self.worktree, &["add", "."]);
            run(&self.worktree, &["commit", "-qm", file]);
        }

        fn kept(&self) -> Option<String> {
            kept_because(&self.checkout, &self.worktree, "main").unwrap()
        }

        fn is_kept_for(&self, reason: &str) {
            let kept = self.kept().expect("something holds it back");
            assert!(kept.contains(reason), "{kept}");
        }
    }

    #[test]
    fn a_pushed_worktree_with_nothing_loose_can_go() {
        assert_eq!(Place::new().kept(), None);
    }

    #[test]
    fn any_change_keeps_it() {
        let place = Place::new();
        write(place.worktree.join("a.txt"), "two\n");
        place.is_kept_for("uncommitted changes: a.txt");
        run(&place.worktree, &["add", "a.txt"]);
        place.is_kept_for("uncommitted changes: a.txt");
        run(&place.worktree, &["reset", "-q", "--hard"]);

        // An untracked file counts whatever the user's git is set to show.
        write(place.worktree.join("notes.md"), "mine");
        run(
            &place.checkout,
            &["config", "status.showUntrackedFiles", "no"],
        );
        place.is_kept_for("uncommitted changes: notes.md");
        std::fs::remove_file(place.worktree.join("notes.md")).unwrap();
        assert_eq!(place.kept(), None);

        // So does one git was told not to look at.
        for (set, clear) in [
            ("--skip-worktree", "--no-skip-worktree"),
            ("--assume-unchanged", "--no-assume-unchanged"),
        ] {
            run(&place.worktree, &["update-index", set, "a.txt"]);
            write(place.worktree.join("a.txt"), "local\n");
            place.is_kept_for("uncommitted changes: a.txt");
            run(&place.worktree, &["update-index", clear, "a.txt"]);
            run(&place.worktree, &["reset", "-q", "--hard"]);
        }
    }

    #[test]
    fn an_ignored_file_keeps_it_unless_it_is_made_again_or_kept_elsewhere() {
        let place = Place::new();
        write(place.worktree.join("node_modules/x/index.js"), "x");
        write(place.worktree.join("packages/a/node_modules/y.js"), "y");
        write(
            place.worktree.join("cached/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        );
        assert_eq!(place.kept(), None);

        write(place.worktree.join(".env"), "KEY=1");
        place.is_kept_for("nowhere else: .env");
        write(place.checkout.join(".env"), "KEY=2");
        place.is_kept_for("nowhere else: .env");
        write(place.checkout.join(".env"), "KEY=1");
        assert_eq!(place.kept(), None);

        write(place.worktree.join("data/deep/results.csv"), "1,2");
        place.is_kept_for("nowhere else: data/");
        write(place.checkout.join("data/deep/results.csv"), "1,2");
        write(place.checkout.join("data/more.csv"), "3");
        assert_eq!(place.kept(), None);
        write(place.worktree.join("data/deep/own.csv"), "4");
        place.is_kept_for("nowhere else: data/");
    }

    #[test]
    fn commits_keep_it_until_they_are_pushed_or_merged() {
        let place = Place::new();
        place.commit("c.txt");
        place.is_kept_for("neither pushed nor merged");

        // Merged as one commit, as GitHub's squash does it.
        run(&place.checkout, &["merge", "-q", "--squash", "topic"]);
        run(&place.checkout, &["commit", "-qm", "squashed"]);
        assert_eq!(place.kept(), None);
        place.commit("d.txt");
        place.is_kept_for("neither pushed nor merged");

        run(&place.checkout, &["merge", "-q", "--no-edit", "topic"]);
        assert_eq!(place.kept(), None);
    }

    #[test]
    fn a_locked_a_detached_and_a_half_merged_one_stay() {
        let place = Place::new();
        let path = place.worktree.to_str().unwrap();
        run(&place.checkout, &["worktree", "lock", path]);
        place.is_kept_for("locked");
        run(&place.checkout, &["worktree", "unlock", path]);

        let nested = place.worktree.join("node_modules/inner");
        run(
            &place.checkout,
            &["worktree", "add", "-qb", "inner", nested.to_str().unwrap()],
        );
        place.is_kept_for("another worktree is inside");
        run(
            &place.checkout,
            &["worktree", "remove", nested.to_str().unwrap()],
        );

        run(
            &place.worktree,
            &[
                "merge",
                "-q",
                "--no-commit",
                "--no-ff",
                "-s",
                "ours",
                "main",
            ],
        );
        run(
            &place.checkout,
            &["commit", "-q", "--allow-empty", "-m", "x"],
        );
        run(
            &place.worktree,
            &[
                "merge",
                "-q",
                "--no-commit",
                "--no-ff",
                "-s",
                "ours",
                "main",
            ],
        );
        place.is_kept_for("a merge is in progress");
        run(&place.worktree, &["merge", "--abort"]);

        run(&place.worktree, &["switch", "-q", "--detach"]);
        place.is_kept_for("no branch");
    }
}
