//! Persistence for projects and worktrees.
//!
//! The rows themselves are `ginka-protocol` types: the CLI and the app read
//! them straight off the wire, so there is one definition of what a project is
//! rather than a domain copy and a wire copy that drift.

use anyhow::{Context as _, Result};
use ginka_protocol::model::StatusNote;
use ginka_protocol::{ProjectName, WorkspaceId};
use rusqlite::{Connection, OptionalExtension};
use std::path::PathBuf;

pub use ginka_protocol::model::{Project, ProjectKind, Worktree};

/// Insert a project, or update the one already stored under its name.
///
/// Upsert rather than insert because registering an existing project is how a
/// user tells Ginka the repository moved on disk.
pub fn insert_project(conn: &Connection, project: &Project) -> Result<()> {
    conn.execute(
        "INSERT INTO projects (name, path, default_branch, label, sort_order, kind, has_origin)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(name) DO UPDATE SET
             path = excluded.path,
             default_branch = excluded.default_branch,
             label = excluded.label,
             sort_order = excluded.sort_order,
             kind = excluded.kind,
             has_origin = excluded.has_origin",
        rusqlite::params![
            project.name.0,
            project.path.to_string_lossy(),
            project.default_branch,
            project.label,
            project.sort_order,
            project.kind.as_str(),
            project.has_origin,
        ],
    )?;
    Ok(())
}

/// Set or clear a project's label. `false` when there is no such project.
pub fn set_label(conn: &Connection, project: &ProjectName, label: Option<&str>) -> Result<bool> {
    Ok(conn.execute(
        "UPDATE projects SET label = ?1 WHERE name = ?2",
        rusqlite::params![label, project.0],
    )? > 0)
}

/// Put a project at `index` in the sidebar order, renumbering every project
/// so the order is dense. `false` when there is no such project.
pub fn move_to(conn: &Connection, project: &ProjectName, index: usize) -> Result<bool> {
    let mut names: Vec<ProjectName> = list_projects(conn)?
        .into_iter()
        .map(|project| project.name)
        .collect();
    let Some(from) = names.iter().position(|name| name == project) else {
        return Ok(false);
    };
    let moved = names.remove(from);
    names.insert(index.min(names.len()), moved);
    let transaction = conn.unchecked_transaction()?;
    for (order, name) in names.iter().enumerate() {
        transaction.execute(
            "UPDATE projects SET sort_order = ?1 WHERE name = ?2",
            rusqlite::params![order as i64, name.0],
        )?;
    }
    transaction.commit()?;
    Ok(true)
}

/// Every project, in sidebar order.
pub fn list_projects(conn: &Connection) -> Result<Vec<Project>> {
    let mut statement = conn.prepare(
        "SELECT name, path, default_branch, label, sort_order, kind, has_origin, folders
         FROM projects ORDER BY sort_order, name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Project {
            name: ProjectName(row.get(0)?),
            path: PathBuf::from(row.get::<_, String>(1)?),
            default_branch: row.get(2)?,
            label: row.get(3)?,
            sort_order: row.get(4)?,
            kind: ProjectKind::parse(&row.get::<_, String>(5)?),
            has_origin: row.get(6)?,
            folders: serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every worktree stored for `project`, pinned ones first.
pub fn list_worktrees(conn: &Connection, project: &ProjectName) -> Result<Vec<Worktree>> {
    let mut statement = conn.prepare(
        "SELECT project_name, name, branch, path, head, pinned, archived, folder, snoozed_until,
                cleaned_at
         FROM worktrees
         WHERE project_name = ?1
         ORDER BY archived, pinned DESC, name",
    )?;
    let rows = statement.query_map([&project.0], |row| {
        Ok(Worktree {
            project: ProjectName(row.get(0)?),
            name: row.get(1)?,
            branch: row.get(2)?,
            path: PathBuf::from(row.get::<_, String>(3)?),
            head: row.get(4)?,
            pinned: row.get(5)?,
            archived: row.get(6)?,
            folder: row.get(7)?,
            snoozed_until: row.get(8)?,
            cleaned_at: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Forget a project. Cascades to its worktrees; leaves the user's code alone.
pub fn remove_project(conn: &Connection, project: &ProjectName) -> Result<bool> {
    let removed = conn.execute("DELETE FROM projects WHERE name = ?1", [&project.0])?;
    Ok(removed > 0)
}

/// The worktree a workspace id names, if it is still stored.
///
/// The id carries the project and the immutable worktree name, which is why
/// this lookup keeps working after an agent switches branches inside it.
pub fn find_worktree(conn: &Connection, workspace: &WorkspaceId) -> Result<Option<Worktree>> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(None);
    };
    Ok(list_worktrees(conn, &project)?
        .into_iter()
        .find(|worktree| worktree.name == name))
}

/// The archived workspaces of `project` whose folder is still there, with
/// when each was archived.
pub fn list_archived(conn: &Connection, project: &ProjectName) -> Result<Vec<(Worktree, i64)>> {
    let mut statement = conn.prepare(
        "SELECT coalesce(archived_at, unixepoch()) FROM worktrees
          WHERE project_name = ?1 AND name = ?2",
    )?;
    list_worktrees(conn, project)?
        .into_iter()
        .filter(|worktree| worktree.archived && worktree.cleaned_at.is_none())
        .map(|worktree| {
            let at = statement.query_row([&project.0, &worktree.name], |row| row.get(0))?;
            Ok((worktree, at))
        })
        .collect()
}

/// Whether an enabled scheduled job runs in a workspace, or in one of its
/// conversations.
pub fn is_scheduled(conn: &Connection, workspace: &WorkspaceId) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM cron_jobs c LEFT JOIN sessions t ON t.id = c.session
             WHERE c.enabled AND ?1 IN (c.workspace, t.workspace_id))",
        [&workspace.0],
        |row| row.get(0),
    )?)
}

/// Record when a workspace's folder was cleaned up, or that it is there.
pub fn set_cleaned(conn: &Connection, workspace: &WorkspaceId, at: Option<i64>) -> Result<()> {
    if let Some((project, name)) = workspace.parts() {
        conn.execute(
            "UPDATE worktrees SET cleaned_at = ?1 WHERE project_name = ?2 AND name = ?3",
            rusqlite::params![at, project.0, name],
        )?;
    }
    Ok(())
}

/// Forget a workspace whose folder is gone. Its conversations stay.
pub fn forget_worktree(conn: &Connection, workspace: &WorkspaceId) -> Result<()> {
    if let Some((project, name)) = workspace.parts() {
        conn.execute(
            "DELETE FROM worktrees WHERE project_name = ?1 AND name = ?2",
            [project.0.as_str(), name],
        )?;
    }
    Ok(())
}

/// Record whether a project has a remote called `origin`.
pub fn set_has_origin(conn: &Connection, project: &ProjectName, has: bool) -> Result<()> {
    conn.execute(
        "UPDATE projects SET has_origin = ?2 WHERE name = ?1",
        rusqlite::params![project.0, has],
    )?;
    Ok(())
}

/// Record the other folders a project's agents work in.
/// [`insert_project`] leaves them alone, so registering it again keeps them.
pub fn set_project_folders(
    conn: &Connection,
    project: &ProjectName,
    folders: &[PathBuf],
) -> Result<()> {
    conn.execute(
        "UPDATE projects SET folders = ?2 WHERE name = ?1",
        rusqlite::params![project.0, serde_json::to_string(folders)?],
    )?;
    Ok(())
}

/// The project's other folders after adding `add` and taking out `remove`.
///
/// One that overlaps the project's own folder is refused: an agent there has
/// it already, and a worktree's agent would be let into the checkout its
/// worktree exists to keep it out of.
pub fn edited_folders(
    project: &Project,
    add: &[PathBuf],
    remove: &[PathBuf],
) -> Result<Vec<PathBuf>> {
    let mut folders = project.folders.clone();
    for path in remove {
        // By its real path too, and as given when it is no longer there.
        let real = path.canonicalize().unwrap_or_else(|_| path.clone());
        let before = folders.len();
        folders.retain(|known| *known != real && known != path);
        anyhow::ensure!(
            folders.len() < before,
            "{} is not one of the project's folders",
            path.display()
        );
    }
    for path in add {
        let real = path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display()))?;
        anyhow::ensure!(real.is_dir(), "{} is not a folder", real.display());
        anyhow::ensure!(
            !crate::checkpoint::undo::paths_overlap(&project.path, &real),
            "{} overlaps the project's own folder, {}",
            real.display(),
            project.path.display()
        );
        if !folders.contains(&real) {
            folders.push(real);
        }
    }
    Ok(folders)
}

/// Put a workspace aside until `until`, or wake it. Returns whether a row
/// was affected.
pub fn set_snooze(conn: &Connection, workspace: &WorkspaceId, until: Option<i64>) -> Result<bool> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    let updated = conn.execute(
        "UPDATE worktrees SET snoozed_until = ?1,
                active_at = CASE WHEN ?1 IS NULL THEN unixepoch() ELSE active_at END
          WHERE project_name = ?2 AND name = ?3",
        rusqlite::params![until, project.0, name],
    )?;
    Ok(updated > 0)
}

/// Bring back a workspace that is put aside or that a rule archived; true
/// when it was either.
pub fn wake(conn: &Connection, workspace: &WorkspaceId) -> Result<bool> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    let woken = conn.execute(
        "UPDATE worktrees
            SET snoozed_until = NULL, archived = archived AND NOT archived_by_rule,
                archived_at = CASE WHEN archived_by_rule THEN NULL ELSE archived_at END,
                archived_by_rule = 0, active_at = unixepoch()
          WHERE project_name = ?1 AND name = ?2 AND cleaned_at IS NULL
            AND (snoozed_until IS NOT NULL OR archived_by_rule)",
        rusqlite::params![project.0, name],
    )?;
    Ok(woken > 0)
}

/// Wake every workspace whose time has come, and say in which projects.
pub fn wake_due(conn: &Connection, now: i64) -> Result<Vec<ProjectName>> {
    let mut statement = conn.prepare(
        "UPDATE worktrees SET snoozed_until = NULL, active_at = ?1
          WHERE snoozed_until <= ?1 RETURNING project_name",
    )?;
    let woken = statement
        .query_map([now], |row| row.get(0).map(ProjectName))?
        .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
    Ok(woken.into_iter().collect())
}

/// How long a workspace has to have been quiet before the end of its pull
/// request archives it, in seconds: whoever merged it may still be there.
pub const QUIET_AFTER_CLOSE: i64 = 60 * 60;

/// Archive what the rules say is done with, and say which workspaces those
/// were: with `idle_since`, any nothing has happened in since; and any of
/// `closed`, workspaces with when their pull request was merged or closed,
/// that nobody has come back to since.
///
/// A project's own checkout, a pinned or snoozed workspace, one with an agent
/// at work, asking or with messages waiting, and one a scheduled job runs in
/// are left alone.
pub fn archive_due(
    conn: &Connection,
    now: i64,
    idle_since: Option<i64>,
    closed: &std::collections::HashMap<WorkspaceId, i64>,
) -> Result<Vec<WorkspaceId>> {
    if idle_since.is_none() && closed.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = conn.prepare(
        "SELECT w.project_name, w.name,
                coalesce(w.active_at, min(s.created_at)),
                max(coalesce(w.active_at, 0), coalesce(max(s.updated_at), 0))
           FROM worktrees w
           JOIN projects p ON p.name = w.project_name
           LEFT JOIN sessions s ON s.workspace_id = w.project_name || '/' || w.name
          WHERE NOT w.archived AND NOT w.pinned AND w.snoozed_until IS NULL
            AND w.path <> p.path
            AND NOT EXISTS (
                SELECT 1 FROM cron_jobs c
                  LEFT JOIN sessions t ON t.id = c.session
                 WHERE c.enabled
                   AND w.project_name || '/' || w.name IN (c.workspace, t.workspace_id))
          GROUP BY w.project_name, w.name
         HAVING coalesce(w.active_at, min(s.created_at)) IS NOT NULL
            AND coalesce(sum(s.state IN ('starting', 'running', 'awaiting_input')
                 OR EXISTS (SELECT 1 FROM queued_messages q WHERE q.session_id = s.id)), 0) = 0",
    )?;
    let quiet = statement
        .query_map([], |row| {
            let (project, name): (String, String) = (row.get(0)?, row.get(1)?);
            Ok((
                WorkspaceId::new(&ProjectName(project), &name),
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut archived = Vec::new();
    for (workspace, since, last) in quiet {
        let idle = idle_since.is_some_and(|idle_since| last <= idle_since);
        let over = closed
            .get(&workspace)
            .is_some_and(|closed| *closed > since && last <= now - QUIET_AFTER_CLOSE);
        if !idle && !over {
            continue;
        }
        let Some((project, name)) = workspace.parts() else {
            continue;
        };
        conn.execute(
            "UPDATE worktrees SET archived = 1, archived_by_rule = 1, archived_at = ?3
              WHERE project_name = ?1 AND name = ?2",
            rusqlite::params![project.0, name, now],
        )?;
        archived.push(workspace);
    }
    Ok(archived)
}

/// Pin or unpin a workspace. Returns whether a row was affected.
///
/// Pinning is ours rather than git's, so it lives only here and reconciliation
/// must never write over it.
pub fn set_pinned(conn: &Connection, workspace: &WorkspaceId, pinned: bool) -> Result<bool> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    let updated = conn.execute(
        "UPDATE worktrees SET pinned = ?1,
                    active_at = CASE WHEN ?1 THEN active_at ELSE unixepoch() END
              WHERE project_name = ?2 AND name = ?3",
        rusqlite::params![pinned, project.0, name],
    )?;
    Ok(updated > 0)
}

/// Pin or unpin 1–256 project-local workspaces in one transaction.
/// All ids are validated before any write. Duplicates count toward the bound
/// but are updated once; archived rows are valid. A refusal or failed write
/// leaves every row unchanged, including its folder and git identity.
pub fn set_pins(
    conn: &Connection,
    project: &ProjectName,
    workspaces: &[WorkspaceId],
    pinned: bool,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for name in batch_names(&tx, project, workspaces)? {
        tx.execute(
            "UPDATE worktrees SET pinned = ?1,
                    active_at = CASE WHEN ?1 THEN active_at ELSE unixepoch() END
              WHERE project_name = ?2 AND name = ?3",
            rusqlite::params![pinned, project.0, name],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Archive or restore 1–256 project-local workspaces atomically.
/// All targets are validated before writing; a failed write rolls back the batch.
/// Duplicates count toward the bound but are updated once. Only sidebar metadata
/// changes: files, git identity, pins, folders and conversations remain intact.
pub fn set_archives(
    conn: &Connection,
    project: &ProjectName,
    workspaces: &[WorkspaceId],
    archived: bool,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for name in batch_names(&tx, project, workspaces)? {
        tx.execute(
            "UPDATE worktrees SET archived = ?1, archived_by_rule = 0,
                    archived_at = CASE WHEN NOT ?1 THEN NULL
                                       WHEN archived THEN coalesce(archived_at, unixepoch())
                                       ELSE unixepoch() END,
                    active_at = CASE WHEN ?1 THEN active_at ELSE unixepoch() END
              WHERE project_name = ?2 AND name = ?3",
            rusqlite::params![archived, project.0, name],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Summarize assigned folder labels for one project, including archived workspaces.
pub fn list_workspace_folders(
    conn: &Connection,
    project: &ProjectName,
) -> Result<Vec<ginka_protocol::WorkspaceFolder>> {
    let mut stmt = conn.prepare(
        "SELECT folder, SUM(NOT archived), SUM(archived) FROM worktrees
         WHERE project_name = ?1 AND folder IS NOT NULL GROUP BY folder ORDER BY folder",
    )?;
    let folders = stmt.query_map([&project.0], |row| {
        Ok(ginka_protocol::WorkspaceFolder {
            name: row.get(0)?,
            active: row.get(1)?,
            archived: row.get(2)?,
        })
    })?;
    Ok(folders.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Assign a project-local sidebar folder, or clear it with a blank or `None`.
///
/// Names are trimmed and limited to 80 characters without control characters.
/// Invalid names leave the previous value intact. Returns whether the immutable
/// workspace id matched a stored row; git reconciliation does not own this value.
pub fn set_folder(
    conn: &Connection,
    workspace: &WorkspaceId,
    folder: Option<&str>,
) -> Result<bool> {
    let folder = validate_folder(folder)?;
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    Ok(conn.execute(
        "UPDATE worktrees SET folder = ?1 WHERE project_name = ?2 AND name = ?3",
        rusqlite::params![folder, project.0, name],
    )? > 0)
}

fn validate_folder(folder: Option<&str>) -> Result<Option<&str>> {
    let folder = folder.map(str::trim).filter(|name| !name.is_empty());
    if let Some(name) = folder {
        anyhow::ensure!(
            !name.chars().any(char::is_control) && name.chars().count() <= 80,
            "folder name must be at most 80 characters without control characters"
        );
    }
    Ok(folder)
}

/// Assign one folder to 1–256 project-local workspaces atomically.
/// Duplicate ids count toward the limit but are updated once. A missing,
/// malformed or foreign id, invalid label, or failed write leaves every row
/// unchanged. Archived workspaces are valid targets; no files are moved.
pub fn set_folders(
    conn: &Connection,
    project: &ProjectName,
    workspaces: &[WorkspaceId],
    folder: Option<&str>,
) -> Result<()> {
    let folder = validate_folder(folder)?;
    let tx = conn.unchecked_transaction()?;
    for name in batch_names(&tx, project, workspaces)? {
        tx.execute(
            "UPDATE worktrees SET folder = ?1 WHERE project_name = ?2 AND name = ?3",
            rusqlite::params![folder, project.0, name],
        )?;
    }
    tx.commit()?;
    Ok(())
}

// Called inside the mutation's transaction, so validation and writes see the
// same registered rows. Batch operations share their bounds and ownership.
fn batch_names(
    conn: &Connection,
    project: &ProjectName,
    workspaces: &[WorkspaceId],
) -> Result<std::collections::BTreeSet<String>> {
    anyhow::ensure!(
        !workspaces.is_empty() && workspaces.len() <= 256,
        "select between 1 and 256 workspaces"
    );
    anyhow::ensure!(
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE name = ?1)",
            [&project.0],
            |row| row.get::<_, bool>(0)
        )?,
        "no project named {project}"
    );
    let mut names = std::collections::BTreeSet::new();
    for workspace in workspaces {
        let (owner, name) = workspace
            .parts()
            .ok_or_else(|| anyhow::anyhow!("invalid workspace id {workspace}"))?;
        anyhow::ensure!(
            owner == *project,
            "workspace {workspace} is outside project {project}"
        );
        anyhow::ensure!(
            find_worktree(conn, workspace)?.is_some(),
            "no workspace named {workspace}"
        );
        names.insert(name.to_owned());
    }
    Ok(names)
}

/// Archive or restore a workspace. Returns whether a row was affected.
///
/// Archive state is app-owned metadata, like pinning. Git reconciliation must
/// preserve it: archiving removes clutter, not the worktree or its history.
pub fn set_archived(conn: &Connection, workspace: &WorkspaceId, archived: bool) -> Result<bool> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    let updated = conn.execute(
        "UPDATE worktrees SET archived = ?1, archived_by_rule = 0,
                    archived_at = CASE WHEN NOT ?1 THEN NULL
                                       WHEN archived THEN coalesce(archived_at, unixepoch())
                                       ELSE unixepoch() END,
                    active_at = CASE WHEN ?1 THEN active_at ELSE unixepoch() END
              WHERE project_name = ?2 AND name = ?3",
        rusqlite::params![archived, project.0, name],
    )?;
    Ok(updated > 0)
}

/// Write, or with `None` clear, a workspace's status note. Returns whether a
/// row was affected.
///
/// `text` is stored as [`StatusNote::normalize`] leaves it, so a blank note
/// clears rather than showing an empty line.
pub fn set_status_note(
    conn: &Connection,
    workspace: &WorkspaceId,
    text: Option<&str>,
    now: i64,
) -> Result<bool> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(false);
    };
    let text = text.and_then(StatusNote::normalize);
    let at = text.as_ref().map(|_| now);
    let updated = conn.execute(
        "UPDATE worktrees SET status_note = ?1, status_note_at = ?2
         WHERE project_name = ?3 AND name = ?4",
        rusqlite::params![text, at, project.0, name],
    )?;
    Ok(updated > 0)
}

/// The status note on a workspace, if one is written.
pub fn status_note(conn: &Connection, workspace: &WorkspaceId) -> Result<Option<StatusNote>> {
    let Some((project, name)) = workspace.parts() else {
        return Ok(None);
    };
    let row = conn
        .query_row(
            "SELECT status_note, status_note_at FROM worktrees
             WHERE project_name = ?1 AND name = ?2",
            rusqlite::params![project.0, name],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )
        .optional()?;
    Ok(match row {
        Some((Some(text), set_at)) => Some(StatusNote {
            text,
            set_at: set_at.unwrap_or_default(),
        }),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn sample() -> Project {
        Project {
            name: ProjectName("comet".into()),
            path: PathBuf::from("/tmp/comet"),
            default_branch: "main".into(),
            label: Some("personal-metal".into()),
            sort_order: 0,
            kind: ProjectKind::Git,
            has_origin: None,
            folders: Vec::new(),
        }
    }

    #[test]
    fn folder_catalog_is_project_local_counts_archived_and_drops_empty_folders() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        let mut other = sample();
        other.name = ProjectName("other".into());
        insert_project(&conn, &other).unwrap();
        for (project, name, folder, archived, pinned) in [
            ("comet", "a", Some("Review"), false, true),
            ("comet", "b", Some("Review"), true, false),
            ("comet", "c", Some("Archive only"), true, false),
            ("comet", "d", None, false, false),
            ("other", "e", Some("Foreign"), false, false),
        ] {
            conn.execute(
                "INSERT INTO worktrees (project_name, name, branch, path, folder, archived, pinned) VALUES (?1, ?2, 'main', ?2, ?3, ?4, ?5)",
                rusqlite::params![project, name, folder, archived, pinned],
            ).unwrap();
        }
        let folders = list_workspace_folders(&conn, &sample().name).unwrap();
        assert_eq!(
            folders
                .iter()
                .map(|f| (f.name.as_str(), f.active, f.archived))
                .collect::<Vec<_>>(),
            vec![("Archive only", 0, 1), ("Review", 1, 1)]
        );
        set_folder(&conn, &WorkspaceId("comet/c".into()), None).unwrap();
        assert_eq!(
            list_workspace_folders(&conn, &sample().name).unwrap().len(),
            1
        );
        assert!(
            list_workspace_folders(&conn, &ProjectName("missing".into()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn batch_archives_validate_all_targets_and_roll_back_failed_writes() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        for (name, pinned, archived) in [("a", false, false), ("b", true, true)] {
            conn.execute("INSERT INTO worktrees (project_name, name, branch, path, folder, pinned, archived) VALUES ('comet', ?1, 'topic', ?1, 'Review', ?2, ?3)", rusqlite::params![name, pinned, archived]).unwrap();
        }
        let a = WorkspaceId("comet/a".into());
        let b = WorkspaceId("comet/b".into());
        let before = list_worktrees(&conn, &sample().name).unwrap();
        for targets in [
            vec![],
            vec![a.clone(), WorkspaceId("comet/missing".into())],
            vec![a.clone(), WorkspaceId("other/b".into())],
            vec![a.clone(), WorkspaceId("invalid".into())],
            vec![a.clone(); 257],
        ] {
            assert!(set_archives(&conn, &sample().name, &targets, true).is_err());
            assert_eq!(list_worktrees(&conn, &sample().name).unwrap(), before);
        }
        assert!(
            set_archives(
                &conn,
                &ProjectName("missing".into()),
                std::slice::from_ref(&a),
                true
            )
            .is_err()
        );
        conn.execute_batch("CREATE TRIGGER refuse_archive_b BEFORE UPDATE OF archived ON worktrees WHEN NEW.name = 'b' BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
        assert!(set_archives(&conn, &sample().name, &[a.clone(), b.clone()], true).is_err());
        assert_eq!(list_worktrees(&conn, &sample().name).unwrap(), before);
        conn.execute_batch("DROP TRIGGER refuse_archive_b").unwrap();
        for archived in [true, true, false] {
            set_archives(
                &conn,
                &sample().name,
                &[a.clone(), b.clone(), a.clone()],
                archived,
            )
            .unwrap();
            for original in &before {
                let mut expected = original.clone();
                expected.archived = archived;
                assert_eq!(
                    find_worktree(&conn, &WorkspaceId::new(&original.project, &original.name))
                        .unwrap()
                        .unwrap(),
                    expected
                );
            }
        }
        // The exact boundary is accepted even when all ids refer to one row.
        set_archives(&conn, &sample().name, &vec![a.clone(); 256], true).unwrap();
        assert!(find_worktree(&conn, &a).unwrap().unwrap().archived);
        assert!(!find_worktree(&conn, &b).unwrap().unwrap().archived);
    }

    #[test]
    fn batch_pins_validate_all_targets_and_roll_back_failed_writes() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        for (name, pinned, archived) in [("a", false, false), ("b", true, true)] {
            conn.execute("INSERT INTO worktrees (project_name, name, branch, path, folder, pinned, archived) VALUES ('comet', ?1, 'topic', ?1, 'Review', ?2, ?3)", rusqlite::params![name, pinned, archived]).unwrap();
        }
        let a = WorkspaceId("comet/a".into());
        let b = WorkspaceId("comet/b".into());
        let before = list_worktrees(&conn, &sample().name).unwrap();
        for targets in [
            vec![],
            vec![a.clone(), WorkspaceId("comet/missing".into())],
            vec![a.clone(), WorkspaceId("other/b".into())],
            vec![a.clone(), WorkspaceId("invalid".into())],
            vec![a.clone(); 257],
        ] {
            assert!(set_pins(&conn, &sample().name, &targets, true).is_err());
            assert_eq!(list_worktrees(&conn, &sample().name).unwrap(), before);
        }
        assert!(
            set_pins(
                &conn,
                &ProjectName("missing".into()),
                std::slice::from_ref(&a),
                true
            )
            .is_err()
        );
        conn.execute_batch("CREATE TRIGGER refuse_pin_b BEFORE UPDATE OF pinned ON worktrees WHEN NEW.name = 'b' BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
        assert!(set_pins(&conn, &sample().name, &[a.clone(), b.clone()], true).is_err());
        assert_eq!(list_worktrees(&conn, &sample().name).unwrap(), before);
        conn.execute_batch("DROP TRIGGER refuse_pin_b").unwrap();
        for pinned in [true, true, false] {
            set_pins(
                &conn,
                &sample().name,
                &[a.clone(), b.clone(), a.clone()],
                pinned,
            )
            .unwrap();
            for original in &before {
                let mut expected = original.clone();
                expected.pinned = pinned;
                assert_eq!(
                    find_worktree(&conn, &WorkspaceId::new(&original.project, &original.name))
                        .unwrap()
                        .unwrap(),
                    expected
                );
            }
        }
        // The exact boundary is accepted even when all ids refer to one row.
        set_pins(&conn, &sample().name, &vec![a.clone(); 256], true).unwrap();
        assert!(find_worktree(&conn, &a).unwrap().unwrap().pinned);
        assert!(!find_worktree(&conn, &b).unwrap().unwrap().pinned);
    }

    #[test]
    fn batch_folders_validate_every_target_and_roll_back_write_failures() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        for name in ["a", "b"] {
            conn.execute("INSERT INTO worktrees (project_name, name, branch, path, folder) VALUES ('comet', ?1, 'main', ?1, 'Before')", [name]).unwrap();
        }
        let a = WorkspaceId("comet/a".into());
        let b = WorkspaceId("comet/b".into());
        for targets in [
            vec![],
            vec![a.clone(), WorkspaceId("comet/missing".into())],
            vec![a.clone(), WorkspaceId("other/b".into())],
            vec![a.clone(), WorkspaceId("invalid".into())],
            vec![a.clone(); 257],
        ] {
            assert!(set_folders(&conn, &sample().name, &targets, Some("After")).is_err());
            assert_eq!(
                find_worktree(&conn, &a).unwrap().unwrap().folder.as_deref(),
                Some("Before")
            );
        }
        assert!(
            set_folders(
                &conn,
                &sample().name,
                &[a.clone(), b.clone()],
                Some("bad\nname")
            )
            .is_err()
        );
        conn.execute_batch("CREATE TRIGGER refuse_b BEFORE UPDATE OF folder ON worktrees WHEN NEW.name = 'b' BEGIN SELECT RAISE(ABORT, 'refused'); END;").unwrap();
        assert!(
            set_folders(
                &conn,
                &sample().name,
                &[a.clone(), b.clone()],
                Some("After")
            )
            .is_err()
        );
        assert_eq!(
            find_worktree(&conn, &a).unwrap().unwrap().folder.as_deref(),
            Some("Before")
        );
        conn.execute_batch("DROP TRIGGER refuse_b").unwrap();
        set_folders(
            &conn,
            &sample().name,
            &[a.clone(), b.clone(), a.clone()],
            Some("  Review  "),
        )
        .unwrap();
        for id in [&a, &b] {
            assert_eq!(
                find_worktree(&conn, id).unwrap().unwrap().folder.as_deref(),
                Some("Review")
            );
        }
        set_folders(&conn, &sample().name, &[a.clone(), b.clone()], Some("   ")).unwrap();
        assert!(find_worktree(&conn, &a).unwrap().unwrap().folder.is_none());
        assert!(find_worktree(&conn, &b).unwrap().unwrap().folder.is_none());
    }

    #[test]
    fn folders_are_trimmed_cleared_and_invalid_names_leave_the_value_intact() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        conn.execute("INSERT INTO worktrees (project_name, name, branch, path) VALUES ('comet', 'work', 'main', '/tmp/work')", []).unwrap();
        let id = WorkspaceId("comet/work".into());
        assert!(set_folder(&conn, &id, Some("  Review  ")).unwrap());
        assert_eq!(
            find_worktree(&conn, &id)
                .unwrap()
                .unwrap()
                .folder
                .as_deref(),
            Some("Review")
        );
        for invalid in ["one\ntwo".to_string(), "a\tb".to_string(), "x".repeat(81)] {
            assert!(set_folder(&conn, &id, Some(&invalid)).is_err());
            assert_eq!(
                find_worktree(&conn, &id)
                    .unwrap()
                    .unwrap()
                    .folder
                    .as_deref(),
                Some("Review")
            );
        }
        assert!(set_folder(&conn, &id, Some("   ")).unwrap());
        assert_eq!(find_worktree(&conn, &id).unwrap().unwrap().folder, None);
        assert!(!set_folder(&conn, &WorkspaceId("comet/missing".into()), None).unwrap());
    }

    #[test]
    fn folders_survive_reopening_the_database_and_accept_eighty_unicode_characters() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("state.db");
        let id = WorkspaceId("comet/work".into());
        let name = "試".repeat(80);
        {
            let conn = db::open(&path).unwrap();
            insert_project(&conn, &sample()).unwrap();
            conn.execute("INSERT INTO worktrees (project_name, name, branch, path) VALUES ('comet', 'work', 'main', '/tmp/work')", []).unwrap();
            assert!(set_folder(&conn, &id, Some(&name)).unwrap());
            assert!(set_archived(&conn, &id, true).unwrap());
        }
        let conn = db::open(&path).unwrap();
        let row = find_worktree(&conn, &id).unwrap().unwrap();
        assert_eq!(row.folder.as_deref(), Some(name.as_str()));
        assert!(row.archived);
        assert!(set_folder(&conn, &id, None).unwrap());
        assert_eq!(find_worktree(&conn, &id).unwrap().unwrap().folder, None);
    }

    #[test]
    fn projects_round_trip() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        let listed = list_projects(&conn).unwrap();
        assert_eq!(listed, vec![sample()]);
    }

    #[test]
    fn inserting_twice_updates_rather_than_duplicating() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        let mut moved = sample();
        moved.path = PathBuf::from("/elsewhere/comet");
        insert_project(&conn, &moved).unwrap();

        let listed = list_projects(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, PathBuf::from("/elsewhere/comet"));
    }

    #[test]
    fn a_status_note_is_written_bounded_and_cleared_by_a_blank() {
        let conn = db::open_in_memory().unwrap();
        insert_project(&conn, &sample()).unwrap();
        conn.execute(
            "INSERT INTO worktrees (project_name, name, branch, path) \
             VALUES ('comet', 'bright-harbor', 'bright-harbor', '/tmp/wt')",
            [],
        )
        .unwrap();
        let workspace = WorkspaceId("comet/bright-harbor".into());
        assert_eq!(status_note(&conn, &workspace).unwrap(), None);

        assert!(set_status_note(&conn, &workspace, Some("  waiting on CI\nlog"), 50).unwrap());
        assert_eq!(
            status_note(&conn, &workspace).unwrap(),
            Some(StatusNote {
                text: "waiting on CI".into(),
                set_at: 50
            })
        );

        assert!(set_status_note(&conn, &workspace, Some("   "), 60).unwrap());
        assert_eq!(status_note(&conn, &workspace).unwrap(), None);
        assert!(
            !set_status_note(&conn, &WorkspaceId("comet/gone".into()), Some("x"), 70).unwrap(),
            "an unknown workspace is not silently accepted"
        );
    }
}
