//! Git-backed checkpoints: a transcript position that maps to a working tree.
//!
//! An agent's work is a sequence of turns, and the interesting question after a
//! bad one is "put it back to how it was three turns ago". A commit on no
//! branch, held alive by a ref under `refs/ginka/checkpoints/`, answers that
//! without touching the user's history — see [`crate::git::snapshot`].
//!
//! Checkpoints are taken by the supervisor at turn boundaries. Restoring is
//! destructive, so it takes one of the current state first: a rewind must
//! never be the thing that loses work.

use crate::git;

pub mod turns;
pub mod undo;

use anyhow::Result;
use ginka_protocol::model::Checkpoint;
use ginka_protocol::{CheckpointId, SessionId, WorkspaceId};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
pub use turns::{Checkpoints, TurnId, TurnStart};

/// The longest label kept for the rewind menu.
const LABEL_LIMIT: usize = 80;

/// The ref that holds a checkpoint's commit alive.
///
/// Under `refs/ginka/` rather than `refs/heads/` so it is invisible to
/// `git branch`, `git log` and the user's own tooling, while still being a
/// reachable root that garbage collection will not take.
pub fn reference(id: &CheckpointId) -> String {
    format!("refs/ginka/checkpoints/{}", id.0)
}

/// Capture the state a turn is about to be handed.
///
/// Called before the agent runs, which is the whole point: a file the user
/// edited in the terminal between turns is part of what the agent was *given*,
/// not part of what it did, and only a snapshot taken at this moment can tell
/// the two apart (`docs/roadmap.md` §3.3 N8). Failing to take it is logged by
/// the caller and the turn carries on — losing the ability to attribute a diff
/// is not a reason to stop an agent.
pub fn begin(workspace_path: &Path, session: &SessionId, turn: u32) -> Result<TurnStart> {
    Checkpoints::new(workspace_path).capture_turn_start(&turn_id(session, turn))
}

/// A worktree a workspace has of another repository, for its checkpoints.
#[derive(Debug, Clone)]
pub struct Place {
    /// The id its checkpoints are listed under.
    pub workspace: WorkspaceId,
    /// Where it is checked out.
    pub path: PathBuf,
}

/// What a turn was handed in every repository of its workspace.
#[derive(Debug, Default)]
pub struct TurnStarts {
    /// The workspace's own worktree; `None` when it could not be captured.
    pub own: Option<TurnStart>,
    /// Its worktrees of other repositories.
    pub others: Vec<(Place, Option<TurnStart>)>,
}

/// [`begin`] in every repository of a workspace. One that cannot be captured
/// is logged and left without a start.
pub fn begin_all(
    workspace_path: &Path,
    others: Vec<Place>,
    session: &SessionId,
    turn: u32,
) -> TurnStarts {
    let capture = |path: &Path| match begin(path, session, turn) {
        Ok(start) => Some(start),
        Err(error) => {
            tracing::warn!(%error, %session, path = %path.display(),
                "could not capture the turn's starting state");
            None
        }
    };
    TurnStarts {
        own: capture(workspace_path),
        others: others
            .into_iter()
            .map(|place| {
                let start = capture(&place.path);
                (place, start)
            })
            .collect(),
    }
}

/// A checkpoint git has taken and the database does not know yet.
#[derive(Debug)]
pub struct Taken {
    checkpoint: Checkpoint,
    /// Where it was taken.
    path: PathBuf,
    /// The snapshot the turn began at, and the commit `HEAD` was on then.
    start: Option<(String, Option<String>)>,
    undo: Option<undo::UndoState>,
}

/// Take a checkpoint in every repository of a workspace, as one in parts: the
/// half that runs git, for as long as the repositories are big, and so the
/// one to run with the database free. [`store`] keeps what it took, the
/// workspace's own first.
///
/// The turn can be undone only where that would undo all of it: one
/// repository that changed and has no evidence takes it from the rest.
pub fn capture_all(
    workspace_path: &Path,
    at: TurnRef<'_>,
    label: &str,
    starts: &TurnStarts,
    now: i64,
) -> Result<Vec<Taken>> {
    let whole = capture(workspace_path, at, label, starts.own.as_ref(), now)?;
    let mut can_undo = whole.undo.is_some();
    let mut taken = vec![whole];
    for (place, start) in &starts.others {
        let at = TurnRef {
            workspace: &place.workspace,
            ..at
        };
        can_undo &= match capture(&place.path, at, label, start.as_ref(), now) {
            Ok(part) => {
                let unchanged = || {
                    start.as_ref().is_some_and(|start| {
                        Checkpoints::new(&place.path)
                            .same_tree(&start.commit, &part.checkpoint.commit)
                            .unwrap_or(false)
                    })
                };
                let can_undo = part.undo.is_some() || unchanged();
                taken.push(part);
                can_undo
            }
            Err(error) => {
                tracing::warn!(%error, workspace = %place.workspace,
                    "could not take a checkpoint");
                false
            }
        };
    }
    if !can_undo {
        for part in &mut taken {
            part.undo = None;
        }
    }
    Ok(taken)
}

/// Snapshot one worktree at the end of a turn, with the evidence its undo
/// needs.
fn capture(
    workspace_path: &Path,
    at: TurnRef<'_>,
    label: &str,
    start: Option<&TurnStart>,
    now: i64,
) -> Result<Taken> {
    let mut checkpoint = snapshot(workspace_path, at, label, now)?;
    checkpoint.has_turn_start = start.is_some();
    let undo = start.and_then(|start| {
        let checkpoints = Checkpoints::new(workspace_path);
        let kept = checkpoints
            .capture_undo(start, &checkpoint.commit)
            .and_then(|state| {
                if let Some(state) = &state {
                    checkpoints.keep_undo(&undo_reference(&checkpoint.id), state)?;
                }
                Ok(state)
            });
        kept.unwrap_or_else(|error| {
            tracing::warn!(%error, workspace = %at.workspace, "this turn cannot be undone");
            None
        })
    });
    Ok(Taken {
        checkpoint,
        path: workspace_path.to_path_buf(),
        start: start.map(|start| (start.commit.clone(), start.base_commit.clone())),
        undo,
    })
}

/// Store what [`capture_all`] took as one checkpoint, all of it or none.
pub fn store(conn: &Connection, taken: &[Taken]) -> Result<()> {
    let transaction = conn.unchecked_transaction()?;
    for part in taken {
        insert(conn, &part.checkpoint)?;
        // Written beside the ending commit rather than instead of it: the pair
        // is what makes "what did this turn change" answerable without
        // attributing a hand edit made between turns to the agent (§3.3 N8).
        let (start, base) = part.start.clone().unzip();
        let undo = part.undo.as_ref().map(serde_json::to_string).transpose()?;
        conn.execute(
            "UPDATE checkpoints SET start_commit = ?2, base_commit = ?3, undo_state = ?4
             WHERE id = ?1",
            rusqlite::params![part.checkpoint.id.0, start, base.flatten(), undo],
        )?;
        if part.checkpoint.id != taken[0].checkpoint.id {
            join(conn, &part.checkpoint, &taken[0].checkpoint)?;
        }
    }
    transaction.commit()?;
    Ok(())
}

/// Let go of what [`capture_all`] took and [`store`] could not keep, which
/// nothing would ever collect otherwise.
pub fn discard(taken: &[Taken]) {
    for part in taken {
        drop_refs(&part.path, &part.checkpoint.id);
    }
}

/// Make `part` a part of the checkpoint `whole`.
pub fn join(conn: &Connection, part: &Checkpoint, whole: &Checkpoint) -> Result<()> {
    conn.execute(
        "UPDATE checkpoints SET part_of = ?2 WHERE id = ?1",
        [&part.id.0, &whole.id.0],
    )?;
    Ok(())
}

/// The turn cannot be undone, or not again.
pub fn forget_undo(conn: &Connection, whole: &CheckpointId) -> Result<()> {
    conn.execute(
        "UPDATE checkpoints SET undo_state = NULL WHERE id = ?1 OR part_of = ?1",
        [&whole.0],
    )?;
    Ok(())
}

/// The checkpoint `id` names or is a part of, then its parts.
pub fn together(conn: &Connection, id: &CheckpointId) -> Result<Vec<Checkpoint>> {
    let mut statement = conn.prepare(&format!(
        "{SELECT} WHERE ?1 IN (id, part_of)
            OR id = (SELECT part_of FROM checkpoints WHERE id = ?1)
            OR part_of = (SELECT part_of FROM checkpoints WHERE id = ?1)
         ORDER BY part_of IS NOT NULL, rowid"
    ))?;
    let rows = statement.query_map([&id.0], read)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The turn a checkpoint belongs to, in the ref namespace's own terms.
pub fn turn_id(session: &SessionId, turn: u32) -> TurnId {
    TurnId::new(&session.0, turn as usize)
}

/// Which turn of which session, in which workspace, a checkpoint belongs to.
///
/// Grouped rather than passed as three positional arguments: they travel
/// together everywhere and a call site reads better naming them than counting
/// them.
#[derive(Debug, Clone, Copy)]
pub struct TurnRef<'a> {
    /// The workspace whose worktree was snapshotted.
    pub workspace: &'a WorkspaceId,
    /// The Ginka session the turn belongs to.
    pub session: &'a SessionId,
    /// The turn's number within the session.
    pub turn: u32,
}

/// Snapshot a worktree and record the checkpoint.
pub fn take(
    conn: &Connection,
    workspace_path: &Path,
    at: TurnRef<'_>,
    label: &str,
    start: Option<&TurnStart>,
    now: i64,
) -> Result<Checkpoint> {
    let mut taken = capture(workspace_path, at, label, start, now)?;
    store(conn, std::slice::from_ref(&taken))?;
    taken.checkpoint.can_undo = taken.undo.is_some();
    Ok(taken.checkpoint)
}

/// The extra reachability root retaining an undo's staged snapshots.
pub fn undo_reference(id: &CheckpointId) -> String {
    format!("refs/ginka/undo/{}", id.0)
}

/// Durable undo evidence, absent for older or unsupported checkpoints.
pub fn undo_state(conn: &Connection, id: &CheckpointId) -> Result<Option<undo::UndoState>> {
    let json: Option<String> = conn.query_row(
        "SELECT undo_state FROM checkpoints WHERE id = ?1",
        [&id.0],
        |row| row.get(0),
    )?;
    json.map(|json| serde_json::from_str(&json))
        .transpose()
        .map_err(Into::into)
}

/// Snapshot the worktree into a checkpoint without storing it: the git half
/// of [`take`], which can run without the database (and so without the
/// daemon's service held). [`insert`] stores it afterwards.
pub fn snapshot(
    workspace_path: &Path,
    at: TurnRef<'_>,
    label: &str,
    now: i64,
) -> Result<Checkpoint> {
    let id = CheckpointId(uuid::Uuid::new_v4().simple().to_string());
    let label = trim_label(label);
    let commit = git::snapshot(
        workspace_path,
        &reference(&id),
        &format!("ginka checkpoint: {label}"),
    )?;
    Ok(Checkpoint {
        id,
        session: at.session.clone(),
        workspace: at.workspace.clone(),
        turn: at.turn,
        commit,
        label,
        has_turn_start: false,
        can_undo: false,
        created_at: now,
    })
}

/// Store a checkpoint that has already been taken.
pub fn insert(conn: &Connection, checkpoint: &Checkpoint) -> Result<()> {
    conn.execute(
        "INSERT INTO checkpoints
            (id, session_id, workspace_id, turn, commit_id, label, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            checkpoint.id.0,
            checkpoint.session.0,
            checkpoint.workspace.0,
            checkpoint.turn,
            checkpoint.commit,
            checkpoint.label,
            checkpoint.created_at,
        ],
    )?;
    Ok(())
}

/// Every checkpoint taken in a workspace, newest first.
pub fn list(conn: &Connection, workspace: &WorkspaceId) -> Result<Vec<Checkpoint>> {
    let mut statement = conn.prepare(&format!("{SELECT} WHERE workspace_id = ?1 {ORDER}"))?;
    let rows = statement.query_map([&workspace.0], read)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// One checkpoint by id.
pub fn get(conn: &Connection, id: &CheckpointId) -> Result<Option<Checkpoint>> {
    let mut statement = conn.prepare(&format!("{SELECT} WHERE id = ?1"))?;
    let mut rows = statement.query_map([&id.0], read)?;
    Ok(rows.next().transpose()?)
}

/// The start and end snapshots of one completed turn, if its start was saved.
/// Older checkpoints without a start cannot identify the turn's own changes.
pub fn turn_commits(conn: &Connection, id: &CheckpointId) -> Result<Option<(String, String)>> {
    let pair = conn.query_row(
        "SELECT start_commit, commit_id FROM checkpoints WHERE id = ?1",
        [&id.0],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?)),
    );
    match pair {
        Ok((Some(start), end)) => Ok(Some((start, end))),
        Ok((None, _)) | Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Drop everything but the newest `keep` checkpoints in a workspace.
///
/// Every checkpoint holds a commit alive through a ref, so a workspace an
/// agent has worked in for a week keeps a week of trees that git would
/// otherwise collect. Rewinding is something done to recent work; past this
/// the reader is reading history rather than undoing it.
///
/// The ref goes first and the row second: a row with no ref is a rewind that
/// fails, and a ref with no row is an object nothing will ever collect. Both
/// are bad, and only the second is invisible. `repositories` are where the
/// parts of the workspace's checkpoints are, which go with them.
///
/// `conn` is locked for each read and write and not while git runs.
pub fn prune(
    conn: &Mutex<Connection>,
    workspace_path: &Path,
    workspace: &WorkspaceId,
    keep: u32,
    repositories: &[PathBuf],
) -> Result<usize> {
    let lock = || conn.lock().unwrap_or_else(|e| e.into_inner());
    let stale: Vec<_> = {
        let conn = lock();
        list(&conn, workspace)?
            .into_iter()
            .skip(keep as usize)
            .map(|checkpoint| Ok((together(&conn, &checkpoint.id)?, checkpoint.id)))
            .collect::<Result<_>>()?
    };
    for (parts, id) in &stale {
        drop_refs(workspace_path, id);
        for part in parts.iter().skip(1) {
            // Which of them it is in costs more to find out than to try.
            for path in repositories {
                drop_refs(path, &part.id);
            }
        }
        lock().execute("DELETE FROM checkpoints WHERE id = ?1", [&id.0])?;
    }
    Ok(stale.len())
}

/// Drop the refs holding a checkpoint's commits.
fn drop_refs(path: &Path, id: &CheckpointId) {
    for reference in [reference(id), undo_reference(id)] {
        // Best-effort: a ref that is already gone -- a worktree removed by
        // hand, a repository re-cloned -- must not stop the row going with it.
        if let Err(error) = git::drop_snapshot(path, &reference) {
            tracing::debug!(%error, reference, "no ref to drop for this checkpoint");
        }
    }
}

/// Cut a label down to something a menu can show.
fn trim_label(label: &str) -> String {
    let single_line: String = label
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_string();
    if single_line.chars().count() <= LABEL_LIMIT {
        return single_line;
    }
    let kept: String = single_line.chars().take(LABEL_LIMIT - 1).collect();
    format!("{kept}…")
}

const SELECT: &str = "SELECT id, session_id, workspace_id, turn, commit_id, label, created_at, start_commit IS NOT NULL, undo_state IS NOT NULL \
     FROM checkpoints";
const ORDER: &str = "ORDER BY created_at DESC, turn DESC";

fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Checkpoint> {
    Ok(Checkpoint {
        id: CheckpointId(row.get(0)?),
        session: SessionId(row.get(1)?),
        workspace: WorkspaceId(row.get(2)?),
        turn: row.get(3)?,
        commit: row.get(4)?,
        label: row.get(5)?,
        created_at: row.get(6)?,
        has_turn_start: row.get(7)?,
        can_undo: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::session;
    use ginka_protocol::model::{Session, SessionState};

    fn stored_session(conn: &Connection) -> SessionId {
        let session = Session {
            id: SessionId("s-1".into()),
            workspace: WorkspaceId("comet/harbor".into()),
            agent: "claude".into(),
            account: ginka_protocol::AccountId("claude".into()),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            state: SessionState::Running,
            title: None,
            summary: None,
            vendor_session_id: None,
            access_mode: Default::default(),
            origin: None,
            side_of: None,
            created_at: 0,
            updated_at: 0,
        };
        session::insert(conn, &session).unwrap();
        session.id
    }

    fn checkpoint(id: &str, turn: u32, at: i64) -> Checkpoint {
        Checkpoint {
            id: CheckpointId(id.into()),
            session: SessionId("s-1".into()),
            workspace: WorkspaceId("comet/harbor".into()),
            turn,
            commit: format!("commit-{id}"),
            label: format!("turn {turn}"),
            has_turn_start: false,
            can_undo: false,
            created_at: at,
        }
    }

    #[test]
    fn checkpoints_list_newest_first() {
        let conn = db::open_in_memory().unwrap();
        stored_session(&conn);
        insert(&conn, &checkpoint("a", 1, 100)).unwrap();
        insert(&conn, &checkpoint("b", 2, 200)).unwrap();

        let listed = list(&conn, &WorkspaceId("comet/harbor".into())).unwrap();
        assert_eq!(listed[0].id.0, "b");
        assert_eq!(
            get(&conn, &CheckpointId("a".into())).unwrap().unwrap().turn,
            1
        );
    }

    #[test]
    fn a_turn_diff_requires_its_saved_start() {
        let conn = db::open_in_memory().unwrap();
        stored_session(&conn);
        let id = CheckpointId("a".into());
        insert(&conn, &checkpoint("a", 1, 100)).unwrap();
        assert!(!list(&conn, &WorkspaceId("comet/harbor".into())).unwrap()[0].has_turn_start);
        assert_eq!(turn_commits(&conn, &id).unwrap(), None);
        conn.execute(
            "UPDATE checkpoints SET start_commit = 'start-a' WHERE id = 'a'",
            [],
        )
        .unwrap();
        assert_eq!(
            turn_commits(&conn, &id).unwrap(),
            Some(("start-a".into(), "commit-a".into()))
        );
        assert!(list(&conn, &WorkspaceId("comet/harbor".into())).unwrap()[0].has_turn_start);
        assert_eq!(
            turn_commits(&conn, &CheckpointId("missing".into())).unwrap(),
            None
        );
    }

    #[test]
    fn a_checkpoints_ref_is_invisible_to_the_users_branch_listing() {
        let reference = reference(&CheckpointId("abc".into()));
        assert_eq!(reference, "refs/ginka/checkpoints/abc");
        assert!(!reference.starts_with("refs/heads/"));
    }

    #[test]
    fn a_label_is_one_trimmed_line() {
        assert_eq!(
            trim_label("  Fixed the parser\nand then some  "),
            "Fixed the parser"
        );
        assert_eq!(
            trim_label("\n\nsecond line is the first real one"),
            "second line is the first real one"
        );
    }

    #[test]
    fn a_long_label_is_cut_to_something_a_menu_can_show() {
        let label = trim_label(&"x".repeat(500));
        assert_eq!(label.chars().count(), LABEL_LIMIT);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn removing_a_session_takes_its_checkpoints_with_it() {
        let conn = db::open_in_memory().unwrap();
        stored_session(&conn);
        insert(&conn, &checkpoint("a", 1, 100)).unwrap();
        conn.execute("DELETE FROM sessions WHERE id = 's-1'", [])
            .unwrap();
        assert!(
            list(&conn, &WorkspaceId("comet/harbor".into()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn pruning_keeps_the_newest_and_drops_the_refs_of_the_rest() {
        // Every checkpoint holds a commit alive, so a workspace worked in for
        // a week keeps a week of trees git would otherwise collect.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        crate::git::tests::repository(&root);
        let conn = db::open_in_memory().unwrap();
        stored_session(&conn);
        let workspace = WorkspaceId("comet/harbor".into());

        for (index, id) in ["a", "b", "c"].iter().enumerate() {
            std::fs::write(root.join("work.txt"), format!("turn {index}\n")).unwrap();
            let taken = take(
                &conn,
                &root,
                TurnRef {
                    workspace: &workspace,
                    session: &SessionId("s-1".into()),
                    turn: index as u32,
                },
                id,
                None,
                100 + index as i64,
            )
            .unwrap();
            assert!(crate::git::head_commit(&root).is_some());
            assert_ne!(taken.commit, "");
        }

        let conn = Mutex::new(conn);
        assert_eq!(prune(&conn, &root, &workspace, 2, &[]).unwrap(), 1);
        let left = list(&conn.lock().unwrap(), &workspace).unwrap();
        assert_eq!(left.len(), 2, "the newest two are what a rewind reaches");
        assert_eq!(left[0].label, "c");
        assert_eq!(left[1].label, "b");
    }

    #[test]
    fn pruning_a_workspace_that_is_within_its_limit_does_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let conn = db::open_in_memory().unwrap();
        stored_session(&conn);
        insert(&conn, &checkpoint("a", 1, 100)).unwrap();

        let workspace = WorkspaceId("comet/harbor".into());
        let conn = Mutex::new(conn);
        assert_eq!(prune(&conn, dir.path(), &workspace, 10, &[]).unwrap(), 0);
        assert_eq!(list(&conn.lock().unwrap(), &workspace).unwrap().len(), 1);
    }
}
