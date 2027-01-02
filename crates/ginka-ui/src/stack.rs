//! The stack a workspace's branch is in, as the Git surface's line says it.

use crate::workspace::SessionRow;
use ginka_protocol::WorkspaceId;
use ginka_protocol::model::Restacked;

/// What the line says, and whether there is something to restack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackLine {
    /// What the branch is on, or what is on it.
    pub text: String,
    /// A branch of the stack is not where it belongs.
    pub due: bool,
}

/// The line for `row` among `rows`; `None` for a branch in no stack.
pub fn line(row: &SessionRow, rows: &[SessionRow]) -> Option<StackLine> {
    let due = |row: &SessionRow| {
        row.stacked_on
            .as_ref()
            .is_some_and(|on| on.behind || on.merged)
    };
    // What a restack from here takes in: everything under it, then
    // everything on it. A row can be listed once per conversation.
    let mut members = vec![row.workspace.clone()];
    let mut is_due = due(row);
    let mut under = row.stacked_on.as_ref().and_then(|on| on.workspace.clone());
    while let Some(workspace) = under.take() {
        if members.contains(&workspace) {
            break;
        }
        if let Some(found) = rows.iter().find(|row| row.workspace == workspace) {
            is_due |= due(found);
            under = found
                .stacked_on
                .as_ref()
                .and_then(|on| on.workspace.clone());
        }
        members.push(workspace);
    }
    let mut above = vec![row.workspace.clone()];
    while let Some(workspace) = above.pop() {
        for found in directly_on(&workspace, rows) {
            if !members.contains(&found.workspace) {
                is_due |= due(found);
                members.push(found.workspace.clone());
                above.push(found.workspace.clone());
            }
        }
    }
    let text = match &row.stacked_on {
        Some(on) if on.merged => rust_i18n::t!("stack.on.merged", branch = on.branch),
        Some(on) if on.behind => rust_i18n::t!("stack.on.behind", branch = on.branch),
        Some(on) => rust_i18n::t!("stack.on", branch = on.branch),
        None => {
            let mut names: Vec<String> = Vec::new();
            for other in directly_on(&row.workspace, rows) {
                // Part-way through a rebase it is on no branch.
                let name = match other.workspace.parts() {
                    Some((_, name)) if other.branch == "HEAD" => name.to_string(),
                    _ => other.branch.to_string(),
                };
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            if names.is_empty() {
                return None;
            }
            rust_i18n::t!("stack.under", branches = names.join(", "))
        }
    };
    Some(StackLine {
        text: text.to_string(),
        due: is_due,
    })
}

/// The rows whose branch is stacked on the one of `under`.
fn directly_on<'a>(
    under: &'a WorkspaceId,
    rows: &'a [SessionRow],
) -> impl Iterator<Item = &'a SessionRow> {
    rows.iter().filter(move |other| {
        !other.archived
            && other
                .stacked_on
                .as_ref()
                .is_some_and(|on| on.workspace.as_ref() == Some(under))
    })
}

/// What a restack did, in a sentence or two.
pub fn summary(done: &Restacked) -> String {
    let mut said = Vec::new();
    if !done.moved.is_empty() || !done.pushed.is_empty() {
        said.push(
            rust_i18n::t!(
                "stack.done",
                moved = done.moved.len(),
                pushed = done.pushed.len()
            )
            .to_string(),
        );
    }
    if let Some(stopped) = &done.stopped {
        said.push(
            rust_i18n::t!(
                "stack.stopped",
                workspace = stopped.workspace,
                files = stopped.paths.join(", ")
            )
            .to_string(),
        );
    }
    said.extend(done.problem.clone());
    if said.is_empty() {
        said.push(rust_i18n::t!("stack.level").to_string());
    }
    said.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::model::{RestackStop, StackedOn};

    fn row(branch: &str, on: Option<(&str, bool)>) -> SessionRow {
        SessionRow {
            workspace: WorkspaceId(format!("comet/{branch}")),
            branch: branch.to_string().into(),
            stacked_on: on.map(|(under, behind)| StackedOn {
                branch: under.into(),
                workspace: Some(WorkspaceId(format!("comet/{under}"))),
                behind,
                merged: false,
            }),
            ..SessionRow::samples().remove(0)
        }
    }

    #[test]
    fn a_line_says_what_is_under_or_on_it_and_finds_work_anywhere_in_the_stack() {
        ginka_core::i18n::apply("en");
        let rows = [
            row("a", None),
            row("b", Some(("a", false))),
            row("c", Some(("b", true))),
            row("alone", None),
        ];
        let of = |index: usize| line(&rows[index], &rows);
        let bottom = of(0).unwrap();
        assert_eq!(bottom.text, "b is stacked on this");
        assert!(bottom.due, "two up, c is behind");
        assert_eq!(of(1).unwrap().text, "Stacked on a");
        assert!(of(1).unwrap().due);
        assert_eq!(of(2).unwrap().text, "Stacked on b, which has moved on");
        assert_eq!(of(3), None);
    }

    #[test]
    fn a_restack_is_summed_up_with_what_stopped_it() {
        ginka_core::i18n::apply("en");
        assert_eq!(
            summary(&Restacked::default()),
            "The stack is in order already."
        );
        let stopped = Restacked {
            stopped: Some(RestackStop {
                workspace: WorkspaceId("comet/b".into()),
                paths: vec!["a.rs".into()],
            }),
            ..Restacked::default()
        };
        assert!(summary(&stopped).contains("comet/b"));
        assert!(summary(&stopped).contains("a.rs"));
    }
}
