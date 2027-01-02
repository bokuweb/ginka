//! Where a conversation can be moved to: what the sidebar's picker offers.

use crate::workspace::{AgentState, ProjectRow, SessionRow};
use ginka_protocol::model::ProjectKind;
use ginka_protocol::{ProjectName, WorkspaceId};

/// A place for a conversation to go on in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveTo {
    /// A worktree of this project, made for it.
    New(ProjectName),
    /// A workspace there is.
    Workspace(WorkspaceId),
}

/// Whether the conversation in `row` can be moved now: there is one, its
/// agent is not at work, and no chat thread is talking to it.
pub fn can_move(row: &SessionRow) -> bool {
    row.session.is_some()
        && row.access_mode.is_some()
        && !row.archived
        && row.state != AgentState::Working
}

/// Where a conversation in `from` can go, each with the project's label and,
/// for a workspace, its name. Other projects come first, since going there is
/// what moving is mostly for.
pub fn destinations(
    from: &WorkspaceId,
    projects: &[ProjectRow],
    rows: &[SessionRow],
) -> Vec<(MoveTo, String)> {
    let own = from.parts().map(|(project, _)| project);
    let (here, others): (Vec<_>, Vec<_>) = projects
        .iter()
        .partition(|project| Some(&project.name) == own.as_ref());
    let mut offered = Vec::new();
    for project in others.into_iter().chain(here) {
        let label = project.label.to_string();
        if project.kind == ProjectKind::Git {
            offered.push((MoveTo::New(project.name.clone()), label.clone()));
        }
        for row in rows.iter().filter(|row| !row.archived) {
            if let Some((owner, name)) = row.workspace.parts()
                && owner == project.name
                && row.workspace != *from
            {
                offered.push((
                    MoveTo::Workspace(row.workspace.clone()),
                    format!("{label} / {name}"),
                ));
            }
        }
    }
    offered
}

/// A branch for the worktree made in `project` for a conversation called
/// `title` that was in `from`: a few words of the title, or the name of the
/// workspace it leaves, and a number when that is taken.
pub fn branch(
    title: &str,
    from: &WorkspaceId,
    project: &ProjectName,
    rows: &[SessionRow],
) -> String {
    let words: Vec<&str> = title.split_whitespace().take(5).collect();
    let slug: String = ginka_protocol::ids::slugify(&words.join(" "))
        .chars()
        .take(40)
        .collect();
    let mut base = slug.trim_matches('-').to_string();
    if base.len() < 3 {
        base = from
            .parts()
            .map_or_else(|| "moved".to_string(), |(_, name)| name.to_string());
    }
    let taken = |name: &str| {
        rows.iter().any(|row| {
            row.workspace.0 == format!("{project}/{name}")
                || row
                    .workspace
                    .parts()
                    .is_some_and(|(owner, _)| owner == *project && row.branch.as_ref() == name)
        })
    };
    std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|name| !taken(name))
        .unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(workspace: &str) -> SessionRow {
        let mut row = SessionRow::samples().remove(0);
        row.workspace = WorkspaceId(workspace.into());
        row.branch = workspace.split_once('/').unwrap().1.to_string().into();
        row.archived = false;
        row
    }

    fn project(name: &str, kind: ProjectKind) -> ProjectRow {
        ProjectRow {
            name: ProjectName(name.into()),
            label: name.to_uppercase().into(),
            path: "".into(),
            default_branch: "main".into(),
            kind,
            unpublished: false,
            folders: Vec::new(),
        }
    }

    #[test]
    fn other_projects_come_first_and_where_it_is_is_not_offered() {
        let projects = [
            project("web", ProjectKind::Git),
            project("notes", ProjectKind::Plain),
            project("api", ProjectKind::Git),
        ];
        let mut gone = row("api/old");
        gone.archived = true;
        let rows = [row("web/main"), row("web/cart"), row("notes/main"), gone];
        let offered: Vec<(MoveTo, String)> =
            destinations(&WorkspaceId("web/cart".into()), &projects, &rows);
        let labels: Vec<&str> = offered.iter().map(|(_, label)| label.as_str()).collect();
        assert_eq!(labels, ["NOTES / main", "API", "WEB", "WEB / main"]);
        assert_eq!(offered[1].0, MoveTo::New(ProjectName("api".into())));
    }

    #[test]
    fn a_branch_is_named_after_the_conversation_and_not_twice() {
        let from = WorkspaceId("web/cart".into());
        let api = ProjectName("api".into());
        let rows = [row("api/fix-the-total"), row("api/cart")];
        assert_eq!(branch("Round the sum", &from, &api, &rows), "round-the-sum");
        assert_eq!(
            branch("Fix the total", &from, &api, &rows),
            "fix-the-total-2"
        );
        assert_eq!(branch("合計を直す", &from, &api, &rows), "cart-2");
    }

    #[test]
    fn a_working_or_connected_conversation_stays() {
        let mut row = row("web/cart");
        row.session = Some(ginka_protocol::SessionId("s".into()));
        row.access_mode = Some(ginka_protocol::AccessMode::Ask);
        row.state = AgentState::Idle;
        assert!(can_move(&row));
        row.access_mode = None;
        assert!(!can_move(&row));
        row.access_mode = Some(ginka_protocol::AccessMode::Ask);
        row.state = AgentState::Working;
        assert!(!can_move(&row));
    }
}
