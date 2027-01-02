//! The service's side of watching pull requests: which are due to be read,
//! and handing what is new to the conversation that watches
//! ([`crate::pr_watch`]).

use super::{Service, failed};
use crate::pr_watch::{self, Reading, Watch};
use crate::{project, session};
use anyhow::Result;
use ginka_protocol::envelope::RpcError;
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::WatchEnd;
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{SessionId, SessionState, WorkspaceId};
use std::path::PathBuf;
use std::sync::Mutex;

/// A watched pull request to read.
pub struct WatchPlan {
    /// The watch as it stood when it was planned.
    pub watch: Watch,
    /// Where to run `gh`.
    pub worktree: PathBuf,
}

/// Read every watched pull request and wake the agents that have news,
/// holding the service only to plan and to send — never while `gh` waits on
/// the network.
pub fn poll_watches_shared(service: &Mutex<Service>) {
    let lock = || {
        service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
    let plans = lock().watch_plan();
    for plan in plans {
        let reading = pr_watch::read(&plan.worktree, plan.watch.number, &plan.watch.url);
        lock().take_watch(plan, reading);
    }
}

impl Service {
    /// Have `session` — the workspace's latest conversation when `None` —
    /// told what happens on a pull request from now on.
    pub fn watch_pull_request(
        &mut self,
        workspace: &WorkspaceId,
        session: Option<SessionId>,
        number: u32,
        url: &str,
    ) -> Result<Response, RpcError> {
        let session = match session {
            Some(session) => self.session(&session)?,
            None => session::latest_for_workspace(&self.conn(), workspace)
                .map_err(failed)?
                .ok_or_else(|| {
                    RpcError::failed(format!(
                        "{workspace} has no conversation to wake; start one first"
                    ))
                })?,
        };
        let now = chrono::Utc::now().timestamp();
        pr_watch::start(&self.conn(), workspace, &session.id, number, url, now).map_err(failed)?;
        self.watch_changed(workspace);
        Ok(Response::Ack)
    }

    /// Stop watching a workspace's pull request.
    pub(super) fn unwatch_pull_request(
        &mut self,
        workspace: &WorkspaceId,
    ) -> Result<Response, RpcError> {
        if pr_watch::forget(&self.conn(), workspace).map_err(failed)? {
            self.watch_changed(workspace);
        }
        Ok(Response::Ack)
    }

    /// Someone stopped this conversation: what it watches must not start it
    /// again.
    pub(super) fn end_watches_of(&self, session: &SessionId) {
        let watches = pr_watch::active(&self.conn()).unwrap_or_default();
        for watch in watches {
            if watch.session == *session {
                self.end_watch(&watch.workspace, WatchEnd::Stopped);
            }
        }
    }

    /// The watched pull requests to read now. One whose agent is working, or
    /// has messages waiting, is left for later: its news waits with it.
    pub fn watch_plan(&mut self) -> Vec<WatchPlan> {
        let watches = match pr_watch::active(&self.conn()) {
            Ok(watches) => watches,
            Err(error) => {
                tracing::warn!(%error, "could not read the watched pull requests");
                return Vec::new();
            }
        };
        let mut plans = Vec::new();
        for watch in watches {
            let found = project::find_worktree(&self.conn(), &watch.workspace);
            let worktree = match found {
                Ok(Some(worktree)) => worktree,
                Ok(None) => {
                    let _ = pr_watch::forget(&self.conn(), &watch.workspace);
                    continue;
                }
                Err(_) => continue,
            };
            if worktree.archived || worktree.cleaned_at.is_some() {
                self.end_watch(&watch.workspace, WatchEnd::Archived);
            } else if self.can_wake(&watch.session) {
                plans.push(WatchPlan {
                    watch,
                    worktree: worktree.path,
                });
            }
        }
        plans
    }

    /// Whether a message to this conversation would start a turn now.
    fn can_wake(&self, session: &SessionId) -> bool {
        let found = session::get(&self.conn(), session);
        match found {
            Ok(Some(found)) => {
                !matches!(
                    found.state,
                    SessionState::Starting | SessionState::Running | SessionState::AwaitingInput
                ) && !self.sessions.would_wait(session)
            }
            // Gone: let the send fail, which is what ends the watch.
            _ => true,
        }
    }

    /// Keep what a read found, and tell the agent what is new in it.
    pub fn take_watch(&mut self, plan: WatchPlan, reading: Result<Reading>) {
        let mut watch = plan.watch;
        // It was ended or begun again, or its agent was sent something,
        // while `gh` was asked: nothing is kept, so nothing is lost.
        let current = pr_watch::active(&self.conn())
            .unwrap_or_default()
            .contains(&watch);
        if !current || !self.can_wake(&watch.session) {
            return;
        }
        let reading = match reading {
            Ok(reading) => reading,
            Err(error) => return self.watch_failed(watch, &format!("{error:#}")),
        };
        if let Some(over) = reading.over {
            return self.end_watch(&watch.workspace, over);
        }
        let (seen, news) = watch.seen.take(&reading, self.quiet_since(&watch));
        if !news.is_empty() {
            if news.only_comments() {
                watch.comment_wakes += 1;
            } else {
                watch.comment_wakes = 0;
            }
            if watch.comment_wakes > pr_watch::MAX_COMMENT_WAKES {
                return self.end_watch(&watch.workspace, WatchEnd::OnlyComments);
            }
            let sent = self.handle(Request::QueueMessage {
                session: watch.session.clone(),
                text: pr_watch::prompt(&watch.workspace, &watch.url, &news),
            });
            if let Err(error) = sent {
                return self.watch_failed(watch, &error.message);
            }
        }
        watch.seen = seen;
        watch.failures = 0;
        if let Err(error) = pr_watch::save(&self.conn(), &watch) {
            tracing::warn!(%error, workspace = %watch.workspace, "could not keep a watch");
        }
    }

    /// When an agent last stopped working in the watched workspace or in the
    /// conversation that watches it.
    fn quiet_since(&self, watch: &Watch) -> i64 {
        let conn = self.conn();
        session::list(&conn, Some(&watch.workspace))
            .unwrap_or_default()
            .into_iter()
            .chain(session::get(&conn, &watch.session).ok().flatten())
            .map(|session| session.updated_at)
            .max()
            .unwrap_or_default()
    }

    /// Count a read or a send that failed, and give up on one that keeps
    /// failing. What was told is not moved on, so the next read tells it.
    fn watch_failed(&self, mut watch: Watch, why: &str) {
        tracing::debug!(why, workspace = %watch.workspace, "could not follow a watched pull request");
        watch.failures += 1;
        let _ = pr_watch::save(&self.conn(), &watch);
        if watch.failures >= pr_watch::MAX_FAILURES {
            self.end_watch(&watch.workspace, WatchEnd::Unreadable);
        }
    }

    fn end_watch(&self, workspace: &WorkspaceId, why: WatchEnd) {
        let ended = pr_watch::end(&self.conn(), workspace, why);
        match ended {
            Ok(true) => {
                tracing::info!(%workspace, ?why, "stopped watching a pull request");
                self.watch_changed(workspace);
            }
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, %workspace, "could not end a watch"),
        }
    }

    fn watch_changed(&self, workspace: &WorkspaceId) {
        if let Some((project, _)) = workspace.parts() {
            self.events.emit(DaemonEvent::WorkspacesChanged { project });
        }
    }
}
