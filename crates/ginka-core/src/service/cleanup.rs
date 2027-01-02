//! Removing the folders of archived workspaces by rule, and making them again.
//!
//! The rule is off until the user sets `cleanup_archived_days`. What may go is
//! decided twice: here, from what Ginka knows, and from git in
//! [`crate::cleanup`]. A workspace whose folder went keeps its row, so its
//! conversations can still be read; restoring it, or a message to it, checks
//! the branch out again at the same path.

use super::*;
use ginka_protocol::model::CleanupCandidate;
use std::path::{Path, PathBuf};

const DAY: i64 = 24 * 60 * 60;

/// An archived workspace whose folder could go, and what asking git takes.
struct Candidate {
    workspace: WorkspaceId,
    checkout: PathBuf,
    path: PathBuf,
    default_branch: String,
    /// The workspace's worktrees of other repositories, which go with it.
    others: Vec<Repository>,
    /// Since when nothing has happened in it.
    since: i64,
    /// Why it stays, as far as Ginka itself can tell.
    held: Option<String>,
}

impl Candidate {
    /// Why the folder stays. Reads the whole worktree; call it without the
    /// service held.
    fn kept(&self) -> Option<String> {
        self.held.clone().or_else(|| {
            let unsure = |error| Some(format!("git could not say: {error:#}"));
            crate::cleanup::kept_because(&self.checkout, &self.path, &self.default_branch)
                .unwrap_or_else(unsure)
                .or_else(|| {
                    self.others
                        .iter()
                        // One removed by hand holds nothing back.
                        .filter(|other| other.path.exists())
                        .find_map(|other| {
                            let base = git::default_branch(&other.folder);
                            crate::cleanup::kept_because(&other.folder, &other.path, &base)
                                .unwrap_or_else(unsure)
                                .map(|reason| format!("{}: {reason}", other.name))
                        })
                })
        })
    }
}

/// Remove the folders the user's rule says are done with, as of `now`, and
/// say whose those were. The worktrees are read and deleted without the
/// service held.
pub fn clean_up_shared(service: &Mutex<Service>, now: i64) -> Vec<WorkspaceId> {
    let lock = || {
        service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let due = lock().cleanup_due(now);
    let mut cleaned = Vec::new();
    for candidate in due {
        let id = &candidate.workspace;
        if let Some(reason) = candidate.kept() {
            tracing::debug!(workspace = %id, reason, "an archived workspace keeps its folder");
            continue;
        }
        // Closed to everything else from here on; what may have happened
        // since it was looked at is looked at again.
        if !lock().begin_cleanup(id, now) {
            continue;
        }
        let removed = match candidate.kept() {
            Some(reason) => Err(reason),
            None => lock()
                .remember_branches(&candidate)
                .and_then(|()| git::remove_worktree(&candidate.checkout, &candidate.path, false))
                // Restoring makes those that went, and leaves the others.
                .and_then(|()| repositories::remove(&candidate.others, false))
                .map_err(|error| format!("{error:#}")),
        };
        match &removed {
            Ok(()) => tracing::info!(workspace = %id, path = %candidate.path.display(),
                "removed an archived workspace's folder"),
            Err(reason) => tracing::warn!(workspace = %id, reason,
                "could not remove an archived workspace's folder"),
        }
        if lock().finish_cleanup(&candidate) {
            cleaned.push(candidate.workspace);
        }
    }
    cleaned
}

impl Service {
    /// Record the branch each of the other worktrees is on, which is what
    /// restoring checks out again. Git keeps it for the workspace's own.
    fn remember_branches(&self, candidate: &Candidate) -> Result<()> {
        let conn = self.conn();
        let Some(worktree) = project::find_worktree(&conn, &candidate.workspace)? else {
            return Ok(());
        };
        let now: Vec<_> = candidate
            .others
            .iter()
            .filter_map(|other| {
                Some(Repository {
                    branch: git::current_branch(&other.path)?,
                    head: git::head_commit(&other.path),
                    ..other.clone()
                })
            })
            .collect();
        repositories::record(&conn, &worktree, &now)
    }

    /// The archived workspaces whose folder is there, with when the rule
    /// would take each.
    fn cleanup_candidates(&self) -> Result<Vec<Candidate>, RpcError> {
        let mut found = Vec::new();
        for project in self.projects()? {
            if project.kind == ProjectKind::Plain {
                continue;
            }
            let archived = project::list_archived(&self.conn(), &project.name).map_err(failed)?;
            for (worktree, archived_at) in archived {
                if worktree.path == project.path {
                    continue;
                }
                let workspace = worktree.workspace_id();
                let sessions = session::list(&self.conn(), Some(&workspace)).map_err(failed)?;
                let last = sessions.iter().map(|session| session.updated_at).max();
                let others = repositories::own(&self.conn(), &worktree).map_err(failed)?;
                found.push(Candidate {
                    others,
                    held: self.held_by(&project, &worktree, &sessions)?,
                    checkout: project.path.clone(),
                    path: worktree.path,
                    default_branch: project.default_branch.clone(),
                    since: archived_at.max(last.unwrap_or(0)),
                    workspace,
                });
            }
        }
        Ok(found)
    }

    /// Why an archived workspace keeps its folder whatever git says of it.
    fn held_by(
        &self,
        project: &Project,
        worktree: &Worktree,
        sessions: &[Session],
    ) -> Result<Option<String>, RpcError> {
        let workspace = worktree.workspace_id();
        let ours = self.paths.worktrees().join(&project.name.0);
        let ours = ours.canonicalize().unwrap_or(ours);
        let active = sessions.iter().any(|session| {
            matches!(
                session.state,
                SessionState::Starting | SessionState::Running | SessionState::AwaitingInput
            ) || self.sessions.is_running(&session.id)
                || self.sessions.queued_count(&session.id) > 0
                || self.refuse_while_in_cli(&session.id).is_err()
        });
        let reason = if let Some(doing) = self.busy.get(&workspace) {
            format!("it is {doing}")
        } else if worktree.path.parent() != Some(ours.as_path()) {
            "Ginka did not make this worktree".into()
        } else if worktree.pinned {
            "it is pinned".into()
        } else if worktree.snoozed_until.is_some() {
            "it is snoozed".into()
        } else if active {
            "an agent is at work in it, or has messages waiting".into()
        } else if !self.terminals.list(&workspace).is_empty() {
            "a terminal is open in it".into()
        } else if project::is_scheduled(&self.conn(), &workspace).map_err(failed)? {
            "a scheduled job runs in it".into()
        } else {
            return Ok(None);
        };
        Ok(Some(reason))
    }

    /// The candidates whose time has come and that nothing here holds back.
    fn cleanup_due(&self, now: i64) -> Vec<Candidate> {
        let days = i64::from(self.settings.cleanup_archived_days);
        if days == 0 {
            return Vec::new();
        }
        let mut due = self.cleanup_candidates().unwrap_or_else(|error| {
            tracing::warn!(error = %error.message, "could not look for folders to clean up");
            Vec::new()
        });
        due.retain(|candidate| candidate.held.is_none() && candidate.since <= now - days * DAY);
        due
    }

    /// Close a workspace for its folder to be removed; false when it is not
    /// due any more.
    fn begin_cleanup(&mut self, workspace: &WorkspaceId, now: i64) -> bool {
        let due = self.cleanup_due(now);
        if !due
            .iter()
            .any(|candidate| candidate.workspace == *workspace)
        {
            return false;
        }
        // Before the folder goes rather than after: the reconciliation with
        // git forgets a workspace without one, unless it is marked.
        let marked = project::set_cleaned(&self.conn(), workspace, Some(now));
        match marked {
            Ok(()) => {
                self.busy.insert(workspace.clone(), "being cleaned up");
                true
            }
            Err(error) => {
                tracing::warn!(%error, %workspace, "could not mark a folder as cleaned up");
                false
            }
        }
    }

    /// Open the workspace again; whether its folder is gone.
    fn finish_cleanup(&mut self, candidate: &Candidate) -> bool {
        let workspace = &candidate.workspace;
        self.busy.remove(workspace);
        let gone = !repositories::is_checked_out(&candidate.path);
        if !gone && let Err(error) = project::set_cleaned(&self.conn(), workspace, None) {
            tracing::warn!(%error, %workspace, "could not take a cleanup back");
        }
        if let Some((project, _)) = workspace.parts() {
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
        gone
    }

    /// Take back the cleanups a daemon that was stopped did not get to.
    pub(super) fn resume_cleanups(&self) {
        for project in self.projects().unwrap_or_default() {
            let conn = self.conn();
            for worktree in project::list_worktrees(&conn, &project.name).unwrap_or_default() {
                if worktree.cleaned_at.is_some()
                    && repositories::is_checked_out(&worktree.path)
                    && let Err(error) = project::set_cleaned(&conn, &worktree.workspace_id(), None)
                {
                    tracing::warn!(%error, "could not take a cleanup back");
                }
            }
        }
    }

    /// What the rule would do with each archived workspace.
    pub(super) fn preview_cleanup(&self, only: Option<&ProjectName>) -> Step {
        let listed = match only {
            Some(name) => self.project(name).map(|_| ()),
            None => Ok(()),
        };
        let candidates = match listed.and_then(|()| self.cleanup_candidates()) {
            Ok(candidates) => candidates,
            Err(error) => return Step::Done(Err(error)),
        };
        let only = only.cloned();
        let days = self.settings.cleanup_archived_days;
        Step::Away(Box::new(move || {
            let workspaces = candidates
                .into_iter()
                .filter(|candidate| {
                    only.is_none() || candidate.workspace.parts().map(|(name, _)| name) == only
                })
                .map(|candidate| CleanupCandidate {
                    kept: candidate.kept(),
                    due_at: (days > 0).then(|| candidate.since + i64::from(days) * DAY),
                    workspace: candidate.workspace,
                    path: candidate.path,
                })
                .collect();
            Box::new(move |_: &mut Service| Ok(Response::Cleanup { days, workspaces }))
        }))
    }

    /// Those of `workspaces` whose folder was removed.
    pub(super) fn cleaned(&self, workspaces: &[WorkspaceId]) -> Vec<Worktree> {
        let conn = self.conn();
        workspaces
            .iter()
            .filter(|workspace| !self.busy.contains_key(workspace))
            .filter_map(|workspace| project::find_worktree(&conn, workspace).ok().flatten())
            .filter(|worktree| worktree.cleaned_at.is_some())
            .collect()
    }

    /// [`Service::cleaned`], for bringing them back: refused while one of them
    /// is being cleaned up or restored.
    pub(super) fn to_restore(&self, workspaces: &[WorkspaceId]) -> Result<Vec<Worktree>, RpcError> {
        for workspace in workspaces {
            if let Some(doing) = self.busy.get(workspace) {
                return Err(RpcError::failed(format!(
                    "{workspace} is {doing}; try again in a moment"
                )));
            }
        }
        Ok(self.cleaned(workspaces))
    }

    /// The workspace a message goes to, should it have to be restored first.
    pub(super) fn cleaned_behind(&self, session: &SessionId) -> Vec<Worktree> {
        self.session(session)
            .map(|session| self.cleaned(&[session.workspace]))
            .unwrap_or_default()
    }

    /// Check the folders out again, then go on with `then`. With one that
    /// cannot be, the rest are still made, `then` does not run, and the
    /// answer says why.
    pub(super) fn restore_then(&mut self, worktrees: Vec<Worktree>, then: Finish) -> Step {
        let mut planned = Vec::new();
        for worktree in worktrees {
            match self.project(&worktree.project) {
                Ok(project) => match repositories::own(&self.conn(), &worktree).map_err(failed) {
                    Ok(others) => planned.push((project, worktree, others)),
                    Err(error) => return Step::Done(Err(error)),
                },
                Err(error) => return Step::Done(Err(error)),
            }
        }
        for (_, worktree, _) in &planned {
            self.busy.insert(worktree.workspace_id(), "being restored");
        }
        Step::Away(Box::new(move || {
            let made: Vec<_> = planned
                .into_iter()
                .map(|(project, worktree, others)| {
                    let again = repositories::make_again;
                    let (branch, head) = (&worktree.branch, worktree.head.as_deref());
                    // Its own last: while that is missing, so is the workspace.
                    let made = others
                        .iter()
                        .try_for_each(|other| {
                            again(
                                &other.folder,
                                &other.path,
                                &other.branch,
                                other.head.as_deref(),
                            )
                            .with_context(|| format!("its worktree of {}", other.name))
                        })
                        .and_then(|()| again(&project.path, &worktree.path, branch, head));
                    (project, worktree, others, made)
                })
                .collect();
            Box::new(move |service: &mut Service| {
                let mut problems = Vec::new();
                for (project, worktree, others, made) in made {
                    let workspace = worktree.workspace_id();
                    service.busy.remove(&workspace);
                    let made =
                        made.and_then(|()| project::set_cleaned(&service.conn(), &workspace, None));
                    match made {
                        Ok(()) => {
                            service.set_up(&project.path, &worktree.path, &workspace);
                            for other in &others {
                                service.set_up(&other.folder, &other.path, &workspace);
                            }
                        }
                        Err(error) => problems.push(format!(
                            "could not make the folder of {workspace} again: {error:#}"
                        )),
                    }
                    service.events.emit(DaemonEvent::WorkspacesChanged {
                        project: project.name,
                    });
                }
                if problems.is_empty() {
                    then(service)
                } else {
                    Err(RpcError::failed(problems.join("; ")))
                }
            })
        }))
    }

    /// Bring back the workspace on `branch` instead of making a second one,
    /// when its folder was removed; `None` when there is none. A branch that
    /// would take another such workspace's folder is refused.
    pub(super) fn reclaim(
        &mut self,
        project: &Project,
        path: &Path,
        branch: &str,
    ) -> Result<Option<Worktree>, RpcError> {
        let known = project::list_worktrees(&self.conn(), &project.name).map_err(failed)?;
        let taken = known.into_iter().find(|worktree| {
            worktree.cleaned_at.is_some()
                && (worktree.branch == branch || worktree.path.file_name() == path.file_name())
        });
        match taken {
            Some(worktree) if worktree.branch == branch => Ok(Some(worktree)),
            Some(worktree) => Err(RpcError::failed(format!(
                "{} belongs to {}, whose folder was cleaned up; remove that workspace or \
                 choose another branch name",
                path.display(),
                worktree.workspace_id()
            ))),
            None => Ok(None),
        }
    }
}
