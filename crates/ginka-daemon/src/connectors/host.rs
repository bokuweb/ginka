//! What every connector asks of the daemon it runs in.
//!
//! Requests on the same handler the CLI and the window use, so a connector
//! has no private path into the service (`docs/connectors.md` §2).

use anyhow::{Result, anyhow};
use ginka_core::connector::config::WorktreeMode;
use ginka_core::service::Service;
use ginka_protocol::model::{Session, SessionOrigin};
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{ProjectName, WorkspaceId};
use std::sync::{Arc, Mutex};

/// The service, as a connector reaches it.
pub(super) struct Host {
    service: Arc<Mutex<Service>>,
}

impl Host {
    pub(super) fn new(service: Arc<Mutex<Service>>) -> Self {
        Self { service }
    }

    pub(super) fn ask(&self, request: Request) -> Result<Response> {
        let mut service = self.service.lock().unwrap_or_else(|e| e.into_inner());
        service
            .handle(request)
            .map_err(|error| anyhow!("{}", error.message))
    }

    /// Every session, or the one still answering `origin`.
    pub(super) fn sessions(&self, origin: Option<SessionOrigin>) -> Result<Vec<Session>> {
        match self.ask(Request::ListSessions {
            workspace: None,
            origin,
        })? {
            Response::Sessions { sessions } => Ok(sessions),
            other => anyhow::bail!("unexpected answer: {other:?}"),
        }
    }

    /// Where a conversation in a project runs: its own checkout, or a
    /// worktree on `branch`, made when there is none yet.
    pub(super) fn workspace_in(
        &self,
        project: &ProjectName,
        mode: WorktreeMode,
        branch: &str,
    ) -> Result<WorkspaceId> {
        match mode {
            WorktreeMode::Shared => self.project_checkout(project),
            WorktreeMode::PerThread => match self.ask(Request::CreateWorkspace {
                project: project.clone(),
                branch: branch.to_string(),
                base: None,
            }) {
                Ok(Response::Workspace { workspace }) => Ok(workspace.worktree.workspace_id()),
                Ok(other) => anyhow::bail!("unexpected answer: {other:?}"),
                // The thread was told to start fresh: its worktree exists.
                Err(error) => self
                    .workspace_on_branch(project, branch)?
                    .ok_or_else(|| anyhow!("could not make a worktree on {branch}: {error}")),
            },
        }
    }

    /// The project's own checkout: the worktree at the project's path, or
    /// the first one there is.
    fn project_checkout(&self, project: &ProjectName) -> Result<WorkspaceId> {
        let path = match self.ask(Request::ListProjects)? {
            Response::Projects { projects } => projects
                .into_iter()
                .find(|found| &found.name == project)
                .map(|found| found.path),
            _ => None,
        };
        let workspaces = match self.ask(Request::ListWorkspaces {
            project: Some(project.clone()),
        })? {
            Response::Workspaces { workspaces } => workspaces,
            other => anyhow::bail!("unexpected answer: {other:?}"),
        };
        workspaces
            .iter()
            .find(|summary| path.as_ref() == Some(&summary.worktree.path))
            .or_else(|| workspaces.first())
            .map(|summary| summary.worktree.workspace_id())
            .ok_or_else(|| anyhow!("project {project} has no worktree to run in"))
    }

    fn workspace_on_branch(
        &self,
        project: &ProjectName,
        branch: &str,
    ) -> Result<Option<WorkspaceId>> {
        match self.ask(Request::ListWorkspaces {
            project: Some(project.clone()),
        })? {
            Response::Workspaces { workspaces } => Ok(workspaces
                .iter()
                .find(|summary| summary.worktree.branch == branch)
                .map(|summary| summary.worktree.workspace_id())),
            other => anyhow::bail!("unexpected answer: {other:?}"),
        }
    }
}

/// Unix seconds.
pub(super) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
