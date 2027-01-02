//! The repositories of a workspace beside its project's own.
//!
//! A project has other folders (`Project::folders`). A new worktree workspace
//! gets a worktree of each that is a repository as well, on a branch of the
//! same name, so that work across several repositories is isolated as a whole.
//! Each is addressed as `<workspace>@<name>` ([`WorkspaceId::in_repository`]),
//! which is what the Git requests take to work in it.
//!
//! A folder that is no repository, and every folder of a workspace that is
//! the project's own checkout or is older than the folder, is worked in where
//! it is. A row in `workspace_repositories` is what tells the two apart, and
//! not whether the worktree is there: an agent must not land in the user's
//! checkout because a worktree went missing.

use crate::git;
use anyhow::{Context, Result};
use ginka_protocol::model::{Project, Worktree};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// One of a workspace's other repositories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repository {
    /// What names it in the workspace's ids; a slug.
    pub name: String,
    /// The project's folder it comes from.
    pub folder: PathBuf,
    /// Where this workspace works on it: a worktree of its own, or `folder`.
    pub path: PathBuf,
    /// Whether `path` is the workspace's own worktree.
    pub own: bool,
    /// The branch the worktree was last known to be on; empty for a folder
    /// that is worked in where it is.
    pub branch: String,
    /// The commit it was last known to be on.
    pub head: Option<String>,
}

/// The worktrees `worktree`'s workspace has of other repositories.
pub fn own(conn: &Connection, worktree: &Worktree) -> Result<Vec<Repository>> {
    let mut statement = conn.prepare(
        "SELECT name, folder, path, branch, head FROM workspace_repositories
          WHERE project_name = ?1 AND workspace_name = ?2 ORDER BY rowid",
    )?;
    let rows = statement.query_map([&worktree.project.0, &worktree.name], |row| {
        Ok(Repository {
            name: row.get(0)?,
            folder: PathBuf::from(row.get::<_, String>(1)?),
            path: PathBuf::from(row.get::<_, String>(2)?),
            own: true,
            branch: row.get(3)?,
            head: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every other repository of the workspace: its own worktrees, and the
/// project's folders that are repositories and are worked in where they are.
pub fn list(conn: &Connection, project: &Project, worktree: &Worktree) -> Result<Vec<Repository>> {
    let mut found = own(conn, worktree)?;
    for folder in &project.folders {
        if found.iter().any(|known| known.folder == *folder) || !is_root(folder) {
            continue;
        }
        found.push(Repository {
            name: free_name(folder, &found),
            folder: folder.clone(),
            path: folder.clone(),
            own: false,
            branch: String::new(),
            head: None,
        });
    }
    Ok(found)
}

/// Where the workspace's agents work on each of the project's other folders,
/// repository or not.
pub fn folders(conn: &Connection, project: &Project, worktree: &Worktree) -> Result<Vec<PathBuf>> {
    let own = own(conn, worktree)?;
    Ok(project
        .folders
        .iter()
        .map(|folder| {
            own.iter()
                .find(|known| known.folder == *folder)
                .map_or(folder, |known| &known.path)
                .clone()
        })
        .collect())
}

/// Record the worktrees made for a workspace.
pub fn record(conn: &Connection, worktree: &Worktree, made: &[Repository]) -> Result<()> {
    for repository in made {
        conn.execute(
            "INSERT OR REPLACE INTO workspace_repositories
                (project_name, workspace_name, name, folder, path, branch, head)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                worktree.project.0,
                worktree.name,
                repository.name,
                repository.folder.to_string_lossy(),
                repository.path.to_string_lossy(),
                repository.branch,
                repository.head,
            ],
        )?;
    }
    Ok(())
}

/// Whether `path` is a worktree some workspace has of another repository.
/// That repository may be a project too, whose own workspace it is not.
pub fn holds(conn: &Connection, path: &Path) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM workspace_repositories WHERE path = ?1)",
        [path.to_string_lossy()],
        |row| row.get(0),
    )?)
}

/// Whether `folder` is the top of a checkout, rather than inside one.
pub(crate) fn is_root(folder: &Path) -> bool {
    folder.join(".git").exists()
}

fn free_name(folder: &Path, taken: &[Repository]) -> String {
    let base = crate::registry::project_name_for(folder);
    std::iter::once(base.clone())
        .chain((2..).map(|suffix| format!("{base}-{suffix}")))
        .find(|name| !taken.iter().any(|known| known.name == *name))
        .expect("the range is unbounded")
}

/// The worktrees made for a new workspace.
#[derive(Debug)]
pub struct CheckedOut {
    /// The workspace's own, as git records its path.
    pub path: PathBuf,
    /// Those of the project's other repositories.
    pub repositories: Vec<Repository>,
}

/// Check `branch` out as a new worktree at `path`, and out of every other
/// repository of the project beside it. `base` is what it is cut from, or the
/// default branch; the others are cut from a branch of that name, or from
/// their own default branch. All of them are made, or none is left.
pub fn check_out_all(
    project: &Project,
    path: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<CheckedOut> {
    let mut made: Vec<(Repository, bool)> = Vec::new();
    let outcome = (|| {
        // Worktrees of one repository cannot share a branch.
        let mut seen = vec![git::common_dir(&project.path)?];
        for folder in &project.folders {
            if !is_root(folder) || git::head_commit(folder).is_none() {
                continue;
            }
            let common = git::common_dir(folder)?;
            if seen.contains(&common) {
                continue;
            }
            seen.push(common);
            let known: Vec<Repository> = made.iter().map(|(known, _)| known.clone()).collect();
            let name = free_name(folder, &known);
            let place = beside(path).join(&name);
            made.push(
                check_out_beside(folder, name, &place, branch, base)
                    .with_context(|| format!("making a worktree of {}", folder.display()))?,
            );
        }
        check_out(
            &project.path,
            path,
            branch,
            base.unwrap_or(&project.default_branch),
        )
    })();
    match outcome {
        Ok(path) => Ok(CheckedOut {
            path,
            repositories: made.into_iter().map(|(repository, _)| repository).collect(),
        }),
        Err(error) => {
            for (repository, new) in &made {
                // One that was there before is not this request's to remove.
                if *new {
                    take_back(repository);
                }
            }
            let _ = std::fs::remove_dir(beside(path));
            Err(error)
        }
    }
}

/// Where a workspace's worktrees of other repositories go: by its own, in
/// directories that have the repositories' names. A slug has no dot, so no
/// workspace can be there.
fn beside(path: &Path) -> PathBuf {
    path.with_extension("folders")
}

/// A worktree of `folder` at `place`, and whether it was made just now.
fn check_out_beside(
    folder: &Path,
    name: String,
    place: &Path,
    wanted: &str,
    base: Option<&str>,
) -> Result<(Repository, bool)> {
    git::prune_worktrees(folder)?;
    let held = git::list_worktrees(folder)?;
    let real = place.canonicalize().unwrap_or_else(|_| place.to_path_buf());
    let repository = |path: PathBuf, branch: String| Repository {
        head: git::head_commit(&path),
        name,
        folder: folder.to_path_buf(),
        path,
        own: true,
        branch,
    };
    // What a workspace of this name left here when its own worktree was
    // removed with git: its work is carried on with, not thrown away.
    if let Some(left) = held.iter().find(|held| held.path == real) {
        anyhow::ensure!(
            left.branch.as_deref() == Some(wanted),
            "{} is there already, on {}",
            real.display(),
            left.branch_label()
        );
        return Ok((repository(real, wanted.to_string()), false));
    }
    let in_use = |branch: &str| {
        held.iter()
            .any(|held| held.branch.as_deref() == Some(branch))
    };
    // The user may have the very branch checked out there. Git lends it to one
    // worktree at a time, so the work is done on one cut from it.
    let (branch, base) = if in_use(wanted) {
        let free = (2..)
            .map(|suffix| format!("{wanted}-{suffix}"))
            .find(|name| !git::branch_exists(folder, name))
            .expect("the range is unbounded");
        (free, wanted.to_string())
    } else {
        let base = base
            .filter(|base| git::branch_exists(folder, base))
            .map(str::to_string)
            .unwrap_or_else(|| git::default_branch(folder));
        (wanted.to_string(), base)
    };
    let path = check_out(folder, place, &branch, &base)?;
    Ok((repository(path, branch), true))
}

/// Remove a worktree made a moment ago for a workspace that was not to be.
fn take_back(repository: &Repository) {
    if let Err(error) = git::remove_worktree(&repository.folder, &repository.path, true) {
        tracing::warn!(%error, path = %repository.path.display(),
            "could not take a worktree back");
    }
    // Only a branch nothing would be lost with.
    let _ = git::delete_merged_branch(&repository.folder, &repository.branch);
}

/// What in the workspace's other worktrees no commit has, as a reason not to
/// remove them unforced.
pub fn unsaved(repositories: &[Repository]) -> Result<Option<String>> {
    for repository in repositories {
        if !repository.path.exists() {
            continue;
        }
        if let Some(path) = git::loose_files(&repository.path)?.changed.first() {
            return Ok(Some(format!(
                "{} has uncommitted changes: {path}",
                repository.name
            )));
        }
    }
    Ok(None)
}

/// Remove the workspace's worktrees of other repositories. Every one is
/// tried; what could not be removed is the error.
pub fn remove(repositories: &[Repository], force: bool) -> Result<()> {
    let mut left = Vec::new();
    for repository in repositories {
        let path = &repository.path;
        if !path.exists() {
            let _ = git::prune_worktrees(&repository.folder);
            continue;
        }
        if let Err(error) = git::remove_worktree(&repository.folder, path, force) {
            left.push(format!("{}: {error:#}", path.display()));
        }
        if let Some(parent) = path.parent() {
            // Goes with the last one; refused while there is another.
            let _ = std::fs::remove_dir(parent);
        }
    }
    anyhow::ensure!(left.is_empty(), "could not remove {}", left.join("; "));
    Ok(())
}

/// Check `branch` out from `base` as a new worktree at `path`, with the
/// ignored files the repository asks every worktree to start with. Returns
/// the path as git records it, which on macOS differs from the one asked for
/// (/var against /private/var).
pub fn check_out(project: &Path, path: &Path, branch: &str, base: &str) -> Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git::add_worktree(project, path, branch, base)?;
    // `.worktreeinclude`, best-effort: a missing `.env` should not cost the
    // reader the worktree itself.
    match crate::worktree_include::copy_included(project, path) {
        Ok(copied) if !copied.is_empty() => {
            tracing::info!(count = copied.len(), "copied .worktreeinclude files");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "could not copy .worktreeinclude files"),
    }
    // …and the heavy ignored directories it shares rather than copies
    // (`.worktreeshare`), on the same terms.
    match crate::worktree_include::link_shared(project, path) {
        Ok(linked) if !linked.is_empty() => {
            tracing::info!(?linked, "linked .worktreeshare directories");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "could not link .worktreeshare directories"),
    }
    Ok(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()))
}

/// Whether there is still a worktree at `path`, rather than nothing or what
/// is left of one.
pub fn is_checked_out(path: &Path) -> bool {
    path.join(".git").exists()
}

/// Check a branch out again where it was, after a cleanup removed it. One that
/// was deleted since is made again at the commit it was on.
pub fn make_again(checkout: &Path, path: &Path, branch: &str, head: Option<&str>) -> Result<()> {
    // Someone may have put it back with git already.
    if is_checked_out(path) {
        return Ok(());
    }
    check_out(checkout, path, branch, head.unwrap_or("HEAD")).map(|_| ())
}
