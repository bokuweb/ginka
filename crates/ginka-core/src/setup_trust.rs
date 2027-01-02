//! Which repositories' setup commands the user has allowed.
//!
//! `.ginka/config.json` arrives with a clone and changes with a pull, and its
//! commands run as the user the moment a worktree is made. So they run only
//! once the user has seen them: exactly those lines are allowed, for that
//! folder, and a changed file is asked about again. A worktree made before
//! the answer is remembered, and set up when it comes.

use crate::setup::{self, Setup};
use anyhow::Result;
use ginka_protocol::model::{FolderSetup, Worktree};
use ginka_protocol::{ProjectName, WorkspaceId};
use rusqlite::{Connection, OptionalExtension as _};
use std::path::Path;

/// Whether `commands` are what the user allowed for `folder`. No commands
/// need no answer.
pub fn allows(conn: &Connection, folder: &Path, commands: &[String]) -> Result<bool> {
    if commands.is_empty() {
        return Ok(true);
    }
    let allowed: Option<String> = conn
        .query_row(
            "SELECT commands FROM trusted_setups WHERE folder = ?1",
            [folder.to_string_lossy()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(allowed.is_some_and(|allowed| {
        serde_json::from_str::<Vec<String>>(&allowed).is_ok_and(|allowed| allowed == commands)
    }))
}

/// Allow `folder` these commands, in place of any before.
pub fn allow(conn: &Connection, folder: &Path, commands: &[String]) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO trusted_setups (folder, commands) VALUES (?1, ?2)",
        rusqlite::params![folder.to_string_lossy(), serde_json::to_string(commands)?],
    )?;
    Ok(())
}

/// Remember that `worktree` was made without running `folder`'s setup.
pub fn wait(conn: &Connection, worktree: &Worktree, folder: &Path) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO waiting_setups (project_name, workspace_name, folder)
         VALUES (?1, ?2, ?3)",
        rusqlite::params![worktree.project.0, worktree.name, folder.to_string_lossy()],
    )?;
    Ok(())
}

/// Forget that a workspace waits: the user wants no setup in it.
pub fn skip(conn: &Connection, project: &ProjectName, workspace: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM waiting_setups WHERE project_name = ?1 AND workspace_name = ?2",
        [&project.0, workspace],
    )?;
    Ok(())
}

/// Take the workspaces that wait for `folder`'s setup, in any project, by
/// project and workspace name. They wait no longer.
pub fn take_waiting(conn: &Connection, folder: &Path) -> Result<Vec<(ProjectName, String)>> {
    let mut statement = conn.prepare(
        "DELETE FROM waiting_setups WHERE folder = ?1 RETURNING project_name, workspace_name",
    )?;
    let taken = statement
        .query_map([folder.to_string_lossy()], |row| {
            Ok((ProjectName(row.get(0)?), row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(taken)
}

/// What `folder`'s file asks for, whether that is allowed, and which of
/// `project`'s workspaces wait for it.
pub fn describe(conn: &Connection, project: &ProjectName, folder: &Path) -> Result<FolderSetup> {
    let (setup, problem) = match setup::read(folder) {
        Ok(setup) => (setup, None),
        Err(error) => (Setup::default(), Some(format!("{error:#}"))),
    };
    let mut waiting = Vec::new();
    // Nothing to run any more is nothing to wait for.
    if problem.is_some() || !setup.commands.is_empty() {
        let mut statement = conn.prepare(
            "SELECT workspace_name FROM waiting_setups
              WHERE project_name = ?1 AND folder = ?2 ORDER BY rowid",
        )?;
        let names = statement.query_map(
            rusqlite::params![project.0, folder.to_string_lossy()],
            |row| row.get::<_, String>(0),
        )?;
        for name in names {
            waiting.push(WorkspaceId::new(project, &name?));
        }
    }
    Ok(FolderSetup {
        folder: folder.to_path_buf(),
        allowed: problem.is_none() && allows(conn, folder, &setup.commands)?,
        commands: setup.commands,
        copy: setup.copy,
        problem,
        waiting,
    })
}
