//! Running scheduled jobs (`docs/cron.md`).
//!
//! The daemon ticks; what is due starts through the same paths a person's
//! request takes, so a scheduled conversation gets its checkpoint and shows
//! in the window like any other.

use super::{Service, failed, now, project, session};
use crate::cron;
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{
    CronJob, CronJobSpec, CronRun, CronRunState, CronScope, CronVia, SessionState, Worktree,
};
use ginka_protocol::{Response, RpcError};
use std::path::PathBuf;

/// How a run ended: its state, a word about it, and when.
type Outcome = (CronRunState, Option<String>, Option<i64>);

impl Service {
    /// Settle the runs that ended and start the jobs that are due.
    pub fn tick_cron(&mut self, now: i64) {
        if let Err(error) = self.try_tick_cron(now) {
            tracing::warn!(error = error.message, "the scheduler could not run");
        }
    }

    fn try_tick_cron(&mut self, now: i64) -> Result<(), RpcError> {
        let settled = self.settle_cron(now)?;
        let due = cron::take_due(&self.conn(), now).map_err(failed)?;
        if !settled && due.is_empty() {
            return Ok(());
        }
        for (job, at) in due {
            let result = if now - at > cron::GRACE_SECS {
                let missed = CronRun {
                    ended_at: Some(now),
                    detail: Some("nothing was running Ginka when it was due".to_string()),
                    ..new_run(&job, at, CronRunState::Missed)
                };
                cron::record(&self.conn(), &missed).map_err(failed)
            } else {
                self.run_cron_job(&job, at).map(drop)
            };
            // One job's trouble is not the next one's.
            if let Err(error) = result {
                tracing::warn!(
                    job = job.id,
                    error = error.message,
                    "a job was not recorded"
                );
            }
        }
        self.events.emit(DaemonEvent::CronChanged);
        Ok(())
    }

    /// Look at every run still going. Answers whether any has ended.
    fn settle_cron(&mut self, now: i64) -> Result<bool, RpcError> {
        let running = cron::running(&self.conn()).map_err(failed)?;
        let mut settled = false;
        for run in running {
            let Some((state, detail, ended)) = self.outcome_of(&run)? else {
                continue;
            };
            // When it ended, rather than when this looked.
            let ended = ended.unwrap_or(now).clamp(run.at.min(now), now);
            cron::finish(&self.conn(), &run.id, state, detail.as_deref(), ended).map_err(failed)?;
            settled = true;
        }
        Ok(settled)
    }

    /// How a run ended and when, if that is known, or `None` while it goes on.
    fn outcome_of(&self, run: &CronRun) -> Result<Option<Outcome>, RpcError> {
        if let Some(id) = &run.session {
            let found = session::get(&self.conn(), id).map_err(failed)?;
            return Ok(match found {
                None => Some((
                    CronRunState::Failed,
                    Some("its session was removed".into()),
                    None,
                )),
                Some(session) if session.is_live() => None,
                Some(session) => {
                    let ended = Some(session.updated_at);
                    Some(match session.state {
                        SessionState::Failed => (CronRunState::Failed, session.summary, ended),
                        SessionState::Cancelled => {
                            (CronRunState::Failed, Some("cancelled".into()), ended)
                        }
                        _ => (CronRunState::Succeeded, None, ended),
                    })
                }
            });
        }
        let file = self.cron_status_file(&run.id);
        if let Ok(code) = std::fs::read_to_string(&file) {
            let ended = std::fs::metadata(&file)
                .and_then(|file| file.modified())
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|since| since.as_secs() as i64);
            let _ = std::fs::remove_file(&file);
            return Ok(Some(match code.trim() {
                "0" => (CronRunState::Succeeded, None, ended),
                code => (CronRunState::Failed, Some(format!("exit {code}")), ended),
            }));
        }
        let open = run
            .terminal
            .as_ref()
            .is_some_and(|terminal| self.terminals.history(terminal).is_ok());
        Ok((!open).then(|| {
            (
                CronRunState::Failed,
                Some("its terminal closed before the command ended".into()),
                None,
            )
        }))
    }

    /// Start a job, or write down why it did not.
    fn run_cron_job(&mut self, job: &CronJob, at: i64) -> Result<CronRun, RpcError> {
        let before = cron::runs(&self.conn(), &job.id).map_err(failed)?;
        let mut run = new_run(job, at, CronRunState::Running);
        if before.iter().any(|run| run.state == CronRunState::Running) {
            run.state = CronRunState::Skipped;
            run.detail = Some("the run before it is still going".into());
        } else {
            // A finished command leaves its terminal open to be read, until
            // the job wants one again.
            for terminal in before.iter().filter_map(|run| run.terminal.as_ref()) {
                let _ = self.terminals.close(terminal);
            }
            if let Err(error) = self.launch_cron(&job.spec, &mut run) {
                run.state = CronRunState::Failed;
                run.detail = Some(error.message);
            }
        }
        if run.state != CronRunState::Running {
            run.ended_at = Some(now());
        }
        cron::record(&self.conn(), &run).map_err(failed)?;
        Ok(run)
    }

    fn launch_cron(&mut self, spec: &CronJobSpec, run: &mut CronRun) -> Result<(), RpcError> {
        let worktree = self.cron_worktree(&spec.scope)?;
        let workspace = worktree.workspace_id();
        match spec.via {
            CronVia::Chat => {
                let Response::Session { session } = self.start_session(
                    workspace,
                    &spec.agent,
                    spec.body.clone(),
                    spec.model.clone(),
                    None,
                    None,
                    None,
                    spec.access_mode,
                    None,
                )?
                else {
                    return Err(RpcError::failed("the session did not start"));
                };
                run.session = Some(session.id);
            }
            CronVia::Terminal => {
                let file = self.cron_status_file(&run.id);
                if let Some(directory) = file.parent() {
                    std::fs::create_dir_all(directory).map_err(failed)?;
                }
                let terminal = self
                    .terminals
                    .open_command(
                        &workspace,
                        &worktree.path,
                        crate::terminal::TerminalCommand {
                            program: std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()),
                            args: cron::shell_args(&spec.body, &file),
                            env: Vec::new(),
                            title: spec.name.clone(),
                            on_exit: None,
                        },
                        24,
                        100,
                    )
                    .map_err(failed)?;
                run.terminal = Some(terminal);
            }
        }
        Ok(())
    }

    /// Where a job runs: the workspace it names, or the project's checkout.
    fn cron_worktree(&self, scope: &CronScope) -> Result<Worktree, RpcError> {
        let worktree = match scope {
            CronScope::Workspace { workspace } => self.worktree(workspace)?,
            CronScope::Project { project } => {
                let project = self.project(project)?;
                let worktrees =
                    project::list_worktrees(&self.conn(), &project.name).map_err(failed)?;
                worktrees
                    .into_iter()
                    .find(|worktree| worktree.path == project.path)
                    .ok_or_else(|| {
                        RpcError::failed(format!("project {} has no checkout", project.name))
                    })?
            }
        };
        if worktree.archived {
            return Err(RpcError::failed(format!(
                "workspace {} is archived",
                worktree.workspace_id()
            )));
        }
        Ok(worktree)
    }

    fn cron_status_file(&self, run: &str) -> PathBuf {
        self.paths.cron().join(run)
    }

    // -- requests ----------------------------------------------------------

    pub(super) fn save_cron_job(
        &mut self,
        id: Option<String>,
        spec: CronJobSpec,
    ) -> Result<Response, RpcError> {
        // Said now, to whoever is asking, rather than at three in the morning.
        self.cron_worktree(&spec.scope)?;
        if spec.via == CronVia::Chat && !self.drivers.ids().iter().any(|known| *known == spec.agent)
        {
            return Err(RpcError::failed(format!("no agent named {}", spec.agent)));
        }
        let job = cron::save(&self.conn(), id.as_deref(), &spec, now()).map_err(failed)?;
        self.events.emit(DaemonEvent::CronChanged);
        Ok(Response::CronJob { job })
    }

    pub(super) fn set_cron_job_enabled(
        &mut self,
        id: &str,
        enabled: bool,
    ) -> Result<Response, RpcError> {
        self.cron_job(id)?;
        let job = cron::set_enabled(&self.conn(), id, enabled, now()).map_err(failed)?;
        self.events.emit(DaemonEvent::CronChanged);
        Ok(Response::CronJob { job })
    }

    pub(super) fn remove_cron_job(&mut self, id: &str) -> Result<Response, RpcError> {
        self.cron_job(id)?;
        cron::remove(&self.conn(), id).map_err(failed)?;
        self.events.emit(DaemonEvent::CronChanged);
        Ok(Response::Ack)
    }

    pub(super) fn run_cron_job_now(&mut self, id: &str) -> Result<Response, RpcError> {
        let job = self.cron_job(id)?;
        self.settle_cron(now())?;
        let run = self.run_cron_job(&job, now())?;
        self.events.emit(DaemonEvent::CronChanged);
        Ok(Response::CronRun { run })
    }

    pub(super) fn cron_runs(&mut self, id: &str) -> Result<Response, RpcError> {
        self.cron_job(id)?;
        self.settle_cron(now())?;
        let runs = cron::runs(&self.conn(), id).map_err(failed)?;
        Ok(Response::CronRuns { runs })
    }

    fn cron_job(&self, id: &str) -> Result<CronJob, RpcError> {
        cron::get(&self.conn(), id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::not_found(format!("no scheduled job with id {id}")))
    }
}

fn new_run(job: &CronJob, at: i64, state: CronRunState) -> CronRun {
    CronRun {
        id: uuid::Uuid::new_v4().simple().to_string(),
        job: job.id.clone(),
        at,
        state,
        detail: None,
        session: None,
        terminal: None,
        ended_at: None,
    }
}
