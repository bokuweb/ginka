//! Scheduled jobs and the record of their runs (`docs/cron.md`).
//!
//! Storage and the rules about time. Starting a session or a terminal is the
//! service's, which calls in here to learn what is due and to say how it went.

use crate::schedule::Schedule;
use anyhow::{Context, Result, bail};
use chrono::{Local, TimeZone as _};
use ginka_protocol::model::{CronJob, CronJobSpec, CronRun, CronRunState, CronScope, CronVia};
use ginka_protocol::provider::AccessMode;
use ginka_protocol::{ProjectName, SessionId, TerminalId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use std::path::Path;

/// How late a run may start, in seconds. Past this, a machine that was asleep
/// at nine does not start the nine o'clock job in the afternoon.
pub const GRACE_SECS: i64 = 10 * 60;
/// How many runs a job keeps.
pub const RUNS_KEPT: u32 = 50;

const JOB: &str = "id, name, schedule, scope, target, via, body, agent, model, access_mode, \
                   enabled, next_run";
const RUN: &str = "id, job, at, state, detail, session, terminal, ended_at";

/// When a schedule next runs, in unix seconds and local time.
pub fn next_after(schedule: &str, now: i64) -> Result<i64> {
    let after = Local
        .timestamp_opt(now, 0)
        .single()
        .context("the clock is out of range")?;
    match Schedule::parse(schedule)?.next(&after) {
        Some(at) => Ok(at.timestamp()),
        None => bail!("`{schedule}` never comes round"),
    }
}

/// Every job, by name.
pub fn list(conn: &Connection) -> Result<Vec<CronJob>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {JOB} FROM cron_jobs ORDER BY name COLLATE NOCASE, id"
    ))?;
    let mut jobs = statement
        .query_map([], row_to_job)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for job in &mut jobs {
        job.last_run = last_run(conn, &job.id)?;
    }
    Ok(jobs)
}

/// One job.
pub fn get(conn: &Connection, id: &str) -> Result<Option<CronJob>> {
    let job = conn
        .query_row(
            &format!("SELECT {JOB} FROM cron_jobs WHERE id = ?1"),
            [id],
            row_to_job,
        )
        .optional()?;
    job.map(|mut job| {
        job.last_run = last_run(conn, id)?;
        Ok(job)
    })
    .transpose()
}

/// Save a job: a new one, enabled, without an `id`; with one, a replacement
/// that stays paused if it was.
pub fn save(conn: &Connection, id: Option<&str>, spec: &CronJobSpec, now: i64) -> Result<CronJob> {
    if spec.name.trim().is_empty() {
        bail!("a scheduled job needs a name");
    }
    if spec.body.trim().is_empty() {
        bail!("a scheduled job needs something to run");
    }
    let schedule = spec.schedule.trim();
    let next = next_after(schedule, now)?;
    let enabled = match id {
        None => true,
        Some(id) => {
            get(conn, id)?
                .with_context(|| format!("no scheduled job with id {id}"))?
                .enabled
        }
    };
    let id = id
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    let (scope, target) = match &spec.scope {
        CronScope::Project { project } => ("project", &project.0),
        CronScope::Workspace { workspace } => ("workspace", &workspace.0),
    };
    conn.execute(
        "INSERT INTO cron_jobs (id, name, schedule, scope, target, via, body, agent, model,
                                access_mode, enabled, next_run)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT (id) DO UPDATE SET
             name = excluded.name, schedule = excluded.schedule, scope = excluded.scope,
             target = excluded.target, via = excluded.via, body = excluded.body,
             agent = excluded.agent, model = excluded.model,
             access_mode = excluded.access_mode, next_run = excluded.next_run",
        params![
            id,
            spec.name.trim(),
            schedule,
            scope,
            target,
            spec.via.as_str(),
            spec.body,
            spec.agent,
            spec.model,
            spec.access_mode.as_str(),
            enabled,
            enabled.then_some(next),
        ],
    )?;
    get(conn, &id)?.context("the job was not stored")
}

/// Pause a job, or let it run again from now on.
pub fn set_enabled(conn: &Connection, id: &str, enabled: bool, now: i64) -> Result<CronJob> {
    let job = get(conn, id)?.with_context(|| format!("no scheduled job with id {id}"))?;
    let next = if enabled {
        Some(next_after(&job.spec.schedule, now)?)
    } else {
        None
    };
    conn.execute(
        "UPDATE cron_jobs SET enabled = ?2, next_run = ?3 WHERE id = ?1",
        params![id, enabled, next],
    )?;
    get(conn, id)?.context("the job is gone")
}

/// Forget a job and its runs. What it started carries on.
pub fn remove(conn: &Connection, id: &str) -> Result<bool> {
    conn.execute("DELETE FROM cron_runs WHERE job = ?1", [id])?;
    Ok(conn.execute("DELETE FROM cron_jobs WHERE id = ?1", [id])? > 0)
}

/// The jobs whose time has come, each already moved on to its next time.
///
/// Moved before it runs: a job that takes the daemon down with it must not
/// be the first thing the next daemon does. Answers with the time each was
/// due, which may be too long ago ([`GRACE_SECS`]).
pub fn take_due(conn: &Connection, now: i64) -> Result<Vec<(CronJob, i64)>> {
    let mut due = Vec::new();
    for job in list(conn)? {
        let Some(at) = job.next_run.filter(|at| job.enabled && *at <= now) else {
            continue;
        };
        conn.execute(
            "UPDATE cron_jobs SET next_run = ?2 WHERE id = ?1",
            params![job.id, next_after(&job.spec.schedule, now).ok()],
        )?;
        due.push((job, at));
    }
    Ok(due)
}

/// Write a run down.
///
/// A job that is skipped every minute for an hour is one line saying so, not
/// sixty that push the runs worth reading out of the history.
pub fn record(conn: &Connection, run: &CronRun) -> Result<()> {
    if matches!(run.state, CronRunState::Skipped | CronRunState::Missed)
        && let Some(last) = last_run(conn, &run.job)?
        && last.state == run.state
    {
        conn.execute("DELETE FROM cron_runs WHERE id = ?1", [&last.id])?;
    }
    conn.execute(
        "INSERT INTO cron_runs (id, job, at, state, detail, session, terminal, ended_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run.id,
            run.job,
            run.at,
            run.state.as_str(),
            run.detail,
            run.session.as_ref().map(|session| &session.0),
            run.terminal.as_ref().map(|terminal| &terminal.0),
            run.ended_at,
        ],
    )?;
    // A run still going is what stops the next one, however old it is.
    conn.execute(
        "DELETE FROM cron_runs WHERE job = ?1 AND state <> 'running' AND rowid NOT IN (
             SELECT rowid FROM cron_runs WHERE job = ?1 ORDER BY at DESC, rowid DESC LIMIT ?2)",
        params![run.job, RUNS_KEPT],
    )?;
    Ok(())
}

/// A run is over.
pub fn finish(
    conn: &Connection,
    run: &str,
    state: CronRunState,
    detail: Option<&str>,
    now: i64,
) -> Result<()> {
    conn.execute(
        "UPDATE cron_runs SET state = ?2, detail = ?3, ended_at = ?4 WHERE id = ?1",
        params![run, state.as_str(), detail, now],
    )?;
    Ok(())
}

/// A job's runs, newest first.
pub fn runs(conn: &Connection, job: &str) -> Result<Vec<CronRun>> {
    query_runs(conn, "job = ?1 ORDER BY at DESC, rowid DESC", [job])
}

/// Every run still going, of every job.
pub fn running(conn: &Connection) -> Result<Vec<CronRun>> {
    query_runs(conn, "state = 'running' ORDER BY at", [])
}

fn last_run(conn: &Connection, job: &str) -> Result<Option<CronRun>> {
    let found = query_runs(conn, "job = ?1 ORDER BY at DESC, rowid DESC LIMIT 1", [job])?;
    Ok(found.into_iter().next())
}

fn query_runs(
    conn: &Connection,
    which: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<CronRun>> {
    let mut statement = conn.prepare(&format!("SELECT {RUN} FROM cron_runs WHERE {which}"))?;
    let runs = statement
        .query_map(params, |row| {
            Ok(CronRun {
                id: row.get(0)?,
                job: row.get(1)?,
                at: row.get(2)?,
                state: CronRunState::parse(&row.get::<_, String>(3)?)
                    .unwrap_or(CronRunState::Failed),
                detail: row.get(4)?,
                session: row.get::<_, Option<String>>(5)?.map(SessionId),
                terminal: row.get::<_, Option<String>>(6)?.map(TerminalId),
                ended_at: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(runs)
}

fn row_to_job(row: &Row<'_>) -> rusqlite::Result<CronJob> {
    let target: String = row.get(4)?;
    Ok(CronJob {
        id: row.get(0)?,
        spec: CronJobSpec {
            name: row.get(1)?,
            schedule: row.get(2)?,
            scope: match row.get::<_, String>(3)?.as_str() {
                "project" => CronScope::Project {
                    project: ProjectName(target),
                },
                _ => CronScope::Workspace {
                    workspace: WorkspaceId(target),
                },
            },
            via: CronVia::parse(&row.get::<_, String>(5)?).unwrap_or_default(),
            body: row.get(6)?,
            agent: row.get(7)?,
            model: row.get(8)?,
            // An unknown mode is never read as a more permissive one.
            access_mode: AccessMode::parse(&row.get::<_, String>(9)?)
                .unwrap_or(AccessMode::ReadOnly),
        },
        enabled: row.get(10)?,
        next_run: row.get(11)?,
        last_run: None,
    })
}

/// The shell arguments a scheduled command runs with.
///
/// Like a quick command it ends in an interactive shell, so the output can be
/// read afterwards; the exit status goes to `status_file` first, which is how
/// the daemon knows the command itself is over.
pub fn shell_args(body: &str, status_file: &Path) -> Vec<String> {
    let file = status_file.to_string_lossy().replace('\'', r"'\''");
    crate::quick_commands::shell_args(&format!(
        "( {body}\n)\ncode=$?\nprintf '%s' \"$code\" > '{file}.part' && mv '{file}.part' '{file}'\n(exit $code)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    /// 2027-01-02 00:00:00 UTC.
    const NOW: i64 = 1_798_848_000;

    fn spec(schedule: &str) -> CronJobSpec {
        CronJobSpec {
            name: "Nightly".into(),
            schedule: schedule.into(),
            scope: CronScope::Project {
                project: ProjectName("comet".into()),
            },
            via: CronVia::Chat,
            body: "check the build".into(),
            agent: "claude".into(),
            model: None,
            access_mode: AccessMode::ReadOnly,
        }
    }

    fn run(job: &str, id: &str, at: i64, state: CronRunState) -> CronRun {
        CronRun {
            id: id.into(),
            job: job.into(),
            at,
            state,
            detail: None,
            session: None,
            terminal: None,
            ended_at: None,
        }
    }

    #[test]
    fn a_job_comes_due_once_and_moves_on() {
        let conn = db::open_in_memory().unwrap();
        let job = save(&conn, None, &spec("* * * * *"), NOW).unwrap();
        assert_eq!(job.spec, spec("* * * * *"));
        assert_eq!(job.next_run, Some(NOW + 60));
        assert!(take_due(&conn, NOW + 59).unwrap().is_empty());
        let due = take_due(&conn, NOW + 300).unwrap();
        assert_eq!(due.len(), 1, "five minutes late is one run, not five");
        assert_eq!(due[0].1, NOW + 60);
        assert!(take_due(&conn, NOW + 300).unwrap().is_empty());
        assert_eq!(
            get(&conn, &job.id).unwrap().unwrap().next_run,
            Some(NOW + 360)
        );
    }

    #[test]
    fn a_paused_job_is_never_due_and_an_edit_does_not_wake_it() {
        let conn = db::open_in_memory().unwrap();
        let job = save(&conn, None, &spec("* * * * *"), NOW).unwrap();
        set_enabled(&conn, &job.id, false, NOW).unwrap();
        let edited = save(&conn, Some(&job.id), &spec("*/5 * * * *"), NOW).unwrap();
        assert!(!edited.enabled);
        assert_eq!(edited.next_run, None);
        assert!(take_due(&conn, NOW + 3_600).unwrap().is_empty());
        let resumed = set_enabled(&conn, &job.id, true, NOW + 3_600).unwrap();
        assert_eq!(
            resumed.next_run,
            Some(NOW + 3_900),
            "what it slept through is not owed"
        );
    }

    #[test]
    fn what_cannot_run_is_refused_when_it_is_saved() {
        let conn = db::open_in_memory().unwrap();
        assert!(save(&conn, None, &spec("0 0 30 2 *"), NOW).is_err());
        assert!(save(&conn, None, &spec("daily"), NOW).is_err());
        assert!(save(&conn, Some("nope"), &spec("@daily"), NOW).is_err());
        let mut empty = spec("@daily");
        empty.body = " ".into();
        assert!(save(&conn, None, &empty, NOW).is_err());
    }

    #[test]
    fn repeated_skips_are_one_line_and_history_is_bounded() {
        let conn = db::open_in_memory().unwrap();
        let job = save(&conn, None, &spec("* * * * *"), NOW).unwrap().id;
        record(&conn, &run(&job, "long", NOW, CronRunState::Running)).unwrap();
        for minute in 1..100 {
            let skip = run(
                &job,
                &format!("skip-{minute}"),
                NOW + minute * 60,
                CronRunState::Skipped,
            );
            record(&conn, &skip).unwrap();
        }
        let history = runs(&conn, &job).unwrap();
        assert_eq!(history.len(), 2, "{history:?}");
        assert_eq!(history[0].id, "skip-99");
        for index in 0..100 {
            let done = run(
                &job,
                &format!("done-{index}"),
                NOW + 10_000 + index,
                CronRunState::Succeeded,
            );
            record(&conn, &done).unwrap();
        }
        assert_eq!(runs(&conn, &job).unwrap().len(), RUNS_KEPT as usize + 1);
        assert_eq!(
            running(&conn).unwrap()[0].id,
            "long",
            "a run still going is not pruned"
        );
        assert!(remove(&conn, &job).unwrap());
        assert!(running(&conn).unwrap().is_empty());
    }
}
