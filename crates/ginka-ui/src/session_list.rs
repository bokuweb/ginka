//! The session list as a flat run of items, for a virtualized list.
//!
//! The sidebar is one column: project headings, the rows under them, and a
//! project's archived rows at its foot. A virtualized list wants one item per
//! thing it draws and a stable way to tell what changed between two frames,
//! so the shape is decided here, with tests, and the view only draws an item.
//! Keyboard navigation reads the same shape, so it can never step onto a row
//! the reader cannot see.

use crate::workspace::{ProjectRow, SessionRow, StatusFilter, session_matches, tree};
use ginka_core::settings::CollapsedWorkspaceFolders;
use ginka_protocol::{ProjectName, WorkspaceId};
use std::collections::BTreeSet;
use std::ops::Range;

/// How many rows the number shortcuts reach.
const SHORTCUTS: usize = 9;

/// One item of the session list. Rows are addressed by their index in the
/// sidebar's flat list of rows, which is what selection is addressed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A project's heading, and how many live rows it has in all.
    Project(ProjectName, usize),
    /// A project-local folder heading; no directory is created or moved.
    Folder(ProjectName, String),
    /// A live session row.
    Row(usize),
    /// The selected project has no live session to list.
    Empty,
    /// The heading of a project's rows put aside, with how many there are,
    /// which opens and closes them.
    SnoozedHeading(usize),
    /// A row put aside, while the section is open.
    Snoozed(usize),
    /// The archived section's heading, which opens and closes it.
    ArchivedHeading,
    /// An archived row, while the section is open.
    Archived(usize),
}

/// Everything that decides what the session list shows.
#[derive(Debug, Clone, Copy)]
pub struct Listing<'a> {
    /// Every registered project, in the reader's own order.
    pub projects: &'a [ProjectRow],
    /// Every session row, live and archived.
    pub rows: &'a [SessionRow],
    /// The project the next chat belongs to, whose archive is listed.
    pub selected: Option<&'a ProjectName>,
    /// The search field's text; blank means no search.
    pub query: &'a str,
    /// Which live rows are listed, by what they are doing.
    pub status: StatusFilter,
    /// Whether the archived section is open.
    pub archived_open: bool,
    /// Whether the rows put aside are shown.
    pub snoozed_open: bool,
    /// Folders the reader has closed.
    pub folders: &'a CollapsedWorkspaceFolders,
    /// Projects the reader has closed, by name.
    pub closed: &'a BTreeSet<String>,
}

impl Listing<'_> {
    /// Whether a search or a status filter is choosing what is listed.
    pub fn is_narrowed(&self) -> bool {
        !self.query.trim().is_empty() || self.status != StatusFilter::All
    }

    /// Whether a project is drawn as its heading alone. Never while the list
    /// is narrowed: a match must not hide behind a chevron.
    pub fn is_closed(&self, project: &str) -> bool {
        !self.is_narrowed() && self.closed.contains(project)
    }

    /// Lay the list out.
    ///
    /// Searching or filtering opens whatever is closed and drops the projects
    /// with nothing to show, without touching either saved preference. The
    /// archive belongs to the selected project and sits at its foot; with no
    /// project selected everything archived follows the last one. Rows put
    /// aside sit above it, and a search finds them in every project.
    pub fn entries(&self) -> Vec<Entry> {
        let searching = !self.query.trim().is_empty();
        let narrowed = self.is_narrowed();
        let groups = tree(self.projects, self.rows);
        let scoped = self
            .selected
            .filter(|selected| groups.iter().any(|group| &group.name == *selected));
        let mut entries = Vec::new();
        let mut unscoped = Vec::new();
        for group in &groups {
            let selected = scoped == Some(&group.name);
            let total = group
                .rows
                .iter()
                .filter(|(_, row)| !row.archived && row.snoozed_until.is_none())
                .count();
            let (archived, mut live): (Vec<_>, Vec<_>) = group
                .rows
                .iter()
                .filter(|(_, row)| session_matches(row, self.query))
                .partition(|(_, row)| row.archived);
            let snoozed: Vec<usize> = live
                .iter()
                .filter(|(_, row)| row.snoozed_until.is_some())
                .filter(|_| selected || searching || scoped.is_none())
                .map(|(index, _)| *index)
                .collect();
            live.retain(|(_, row)| row.snoozed_until.is_none() && self.status.admits(row.state));
            live.sort_by(|(_, left), (_, right)| left.compare_list(right));
            let archived = archived.iter().map(|(index, _)| *index);
            if scoped.is_none() {
                unscoped.extend(archived.clone());
            }
            let keeps_others = (selected && archived.len() > 0)
                || ((selected || searching) && !snoozed.is_empty());
            if narrowed && live.is_empty() && !keeps_others {
                continue;
            }
            entries.push(Entry::Project(group.name.clone(), total));
            if self.is_closed(&group.name.0) {
                continue;
            }
            if selected && total == 0 {
                entries.push(Entry::Empty);
            }
            let mut folder = None;
            for (index, row) in live {
                if !row.pinned && row.folder.as_ref() != folder {
                    folder = row.folder.as_ref();
                    if let Some(name) = folder {
                        entries.push(Entry::Folder(group.name.clone(), name.clone()));
                    }
                }
                let hidden = !searching
                    && !row.pinned
                    && row
                        .folder
                        .as_ref()
                        .is_some_and(|name| self.folders.is_collapsed(&group.name, name));
                if !hidden {
                    entries.push(Entry::Row(*index));
                }
            }
            if !snoozed.is_empty() {
                entries.push(Entry::SnoozedHeading(snoozed.len()));
                // A search that finds these should show them.
                if self.snoozed_open || searching {
                    entries.extend(snoozed.into_iter().map(Entry::Snoozed));
                }
            }
            if selected {
                self.archive(archived.collect(), &mut entries);
            }
        }
        self.archive(unscoped, &mut entries);
        entries
    }

    fn archive(&self, archived: Vec<usize>, entries: &mut Vec<Entry>) {
        if archived.is_empty() {
            return;
        }
        entries.push(Entry::ArchivedHeading);
        if self.archived_open {
            entries.extend(archived.into_iter().map(Entry::Archived));
        }
    }

    /// The live conversations on the list, top to bottom: what next and
    /// previous step through.
    pub fn live(&self) -> Vec<WorkspaceId> {
        self.entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Row(index) => self.rows.get(*index).map(|row| row.workspace.clone()),
                _ => None,
            })
            .collect()
    }

    /// The conversation a number shortcut opens, counting from nought. A row
    /// that is closed, archived or filtered away takes no number.
    pub fn shortcut(&self, index: usize) -> Option<WorkspaceId> {
        (index < SHORTCUTS)
            .then(|| self.live().into_iter().nth(index))
            .flatten()
    }
}

/// Row indices in displayed order, including archives only while visible.
/// Headings and footnotes cannot become batch-selection targets.
pub fn row_indices(entries: &[Entry]) -> Vec<usize> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Row(index) | Entry::Snoozed(index) | Entry::Archived(index) => Some(*index),
            _ => None,
        })
        .collect()
}

/// The run of items belonging to `project`, heading included: what the view
/// draws one outline around. `None` when the project is not listed.
pub fn group_span(entries: &[Entry], project: &ProjectName) -> Option<Range<usize>> {
    let start = entries
        .iter()
        .position(|entry| matches!(entry, Entry::Project(name, _) if name == project))?;
    let length = entries[start + 1..]
        .iter()
        .position(|entry| matches!(entry, Entry::Project(..)))
        .unwrap_or(entries.len() - start - 1);
    Some(start..start + 1 + length)
}

/// The first item that differs between two layouts — where a list must
/// measure again from — or `None` when they are the same.
pub fn first_difference(before: &[Entry], after: &[Entry]) -> Option<usize> {
    before
        .iter()
        .zip(after)
        .position(|(was, is)| was != is)
        .or_else(|| (before.len() != after.len()).then(|| before.len().min(after.len())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::AgentState;
    use ginka_protocol::model::ProjectKind;

    fn project(name: &str) -> ProjectRow {
        ProjectRow {
            name: ProjectName(name.into()),
            label: name.to_string().into(),
            path: format!("/tmp/{name}").into(),
            default_branch: "main".into(),
            kind: ProjectKind::Git,
            unpublished: false,
            folders: Vec::new(),
        }
    }

    fn row(project: &str, index: usize) -> SessionRow {
        let mut row = SessionRow::samples().remove(0);
        row.workspace = WorkspaceId(format!("{project}/work-{index}"));
        row.title = format!("Task {index}").into();
        row.origin = project.to_string().into();
        row.state = AgentState::Idle;
        row.pinned = false;
        row.archived = false;
        row.folder = None;
        row.snoozed_until = None;
        row
    }

    fn heading(name: &str, total: usize) -> Entry {
        Entry::Project(ProjectName(name.into()), total)
    }

    fn folder(project: &str, name: &str) -> Entry {
        Entry::Folder(ProjectName(project.into()), name.into())
    }

    /// Owns what a [`Listing`] borrows, with nothing narrowed or closed.
    struct Fixture {
        projects: Vec<ProjectRow>,
        rows: Vec<SessionRow>,
        selected: Option<ProjectName>,
        query: &'static str,
        status: StatusFilter,
        archived_open: bool,
        snoozed_open: bool,
        folders: CollapsedWorkspaceFolders,
        closed: BTreeSet<String>,
    }

    impl Fixture {
        fn new(projects: &[&str], rows: Vec<SessionRow>) -> Self {
            Self {
                projects: projects.iter().map(|name| project(name)).collect(),
                rows,
                selected: None,
                query: "",
                status: StatusFilter::All,
                archived_open: false,
                snoozed_open: false,
                folders: Default::default(),
                closed: BTreeSet::new(),
            }
        }

        fn listing(&self) -> Listing<'_> {
            Listing {
                projects: &self.projects,
                rows: &self.rows,
                selected: self.selected.as_ref(),
                query: self.query,
                status: self.status,
                archived_open: self.archived_open,
                snoozed_open: self.snoozed_open,
                folders: &self.folders,
                closed: &self.closed,
            }
        }

        fn entries(&self) -> Vec<Entry> {
            self.listing().entries()
        }

        fn id(&self, index: usize) -> WorkspaceId {
            self.rows[index].workspace.clone()
        }
    }

    #[test]
    fn projects_keep_the_readers_order_and_attention_sorts_inside_them() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![row("comet", 0), row("aurora", 1), row("aurora", 2)],
        );
        list.rows[2].state = AgentState::Working;
        assert_eq!(
            list.entries(),
            [
                heading("comet", 1),
                Entry::Row(0),
                heading("aurora", 2),
                Entry::Row(2),
                Entry::Row(1),
            ]
        );
    }

    #[test]
    fn folders_group_rows_after_pins() {
        let mut list = Fixture::new(&["comet"], (0..4).map(|n| row("comet", n)).collect());
        list.rows[0].folder = Some("Review".into());
        list.rows[1].folder = Some("Build".into());
        list.rows[2].folder = Some("Review".into());
        list.rows[2].pinned = true;
        assert_eq!(
            list.entries(),
            [
                heading("comet", 4),
                Entry::Row(2),
                Entry::Row(3),
                folder("comet", "Build"),
                Entry::Row(1),
                folder("comet", "Review"),
                Entry::Row(0),
            ]
        );
    }

    #[test]
    fn a_closed_folder_hides_only_its_unpinned_members_in_its_own_project() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![row("comet", 0), row("comet", 1), row("aurora", 2)],
        );
        for row in &mut list.rows {
            row.folder = Some("Review".into());
        }
        list.rows[1].pinned = true;
        list.folders
            .set_collapsed(&ProjectName("comet".into()), "Review", true);
        assert_eq!(row_indices(&list.entries()), [1, 2]);
        assert!(list.entries().contains(&folder("comet", "Review")));

        list.query = "Review";
        assert_eq!(row_indices(&list.entries()), [1, 0, 2], "a search opens it");
        list.query = " \t ";
        assert_eq!(
            row_indices(&list.entries()),
            [1, 2],
            "a blank search is none"
        );
    }

    #[test]
    fn a_closed_project_is_one_line_until_something_narrows_the_list() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![row("comet", 0), row("comet", 1), row("aurora", 2)],
        );
        list.closed.insert("comet".into());
        list.selected = Some(ProjectName("comet".into()));
        assert_eq!(
            list.entries(),
            [heading("comet", 2), heading("aurora", 1), Entry::Row(2)]
        );
        list.query = "task 1";
        assert_eq!(list.entries(), [heading("comet", 2), Entry::Row(1)]);
        list.query = "";
        list.rows[0].state = AgentState::Working;
        list.status = StatusFilter::Working;
        assert_eq!(list.entries(), [heading("comet", 2), Entry::Row(0)]);
    }

    #[test]
    fn the_archive_sits_at_the_foot_of_the_selected_project() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![
                row("comet", 0),
                row("comet", 1),
                row("aurora", 2),
                row("aurora", 3),
            ],
        );
        list.rows[1].archived = true;
        list.rows[3].archived = true;
        list.selected = Some(ProjectName("comet".into()));
        assert_eq!(
            list.entries(),
            [
                heading("comet", 1),
                Entry::Row(0),
                Entry::ArchivedHeading,
                heading("aurora", 1),
                Entry::Row(2),
            ]
        );
        list.archived_open = true;
        assert_eq!(
            list.entries()[2..4],
            [Entry::ArchivedHeading, Entry::Archived(1)]
        );
        list.selected = None;
        assert_eq!(row_indices(&list.entries()), [0, 2, 1, 3], "then all of it");
    }

    #[test]
    fn rows_put_aside_sit_above_the_archive_and_out_of_the_way() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![
                row("comet", 0),
                row("comet", 1),
                row("comet", 2),
                row("aurora", 3),
            ],
        );
        list.rows[1].snoozed_until = Some(1);
        list.rows[2].archived = true;
        list.rows[3].snoozed_until = Some(1);
        list.selected = Some(ProjectName("comet".into()));
        assert_eq!(
            list.entries(),
            [
                heading("comet", 1),
                Entry::Row(0),
                Entry::SnoozedHeading(1),
                Entry::ArchivedHeading,
                heading("aurora", 0),
            ]
        );
        list.snoozed_open = true;
        assert_eq!(row_indices(&list.entries()), [0, 1]);
        assert_eq!(list.listing().live(), [list.id(0)], "not stepped through");

        // A search opens them, in whichever project they are.
        list.snoozed_open = false;
        list.query = "task 3";
        assert_eq!(
            list.entries(),
            [
                heading("aurora", 0),
                Entry::SnoozedHeading(1),
                Entry::Snoozed(3)
            ]
        );
        // With no project selected, each has its own.
        list.query = "";
        list.selected = None;
        let headings = |entries: &[Entry]| {
            let snoozed = |entry: &&Entry| matches!(entry, Entry::SnoozedHeading(_));
            entries.iter().filter(snoozed).count()
        };
        assert_eq!(headings(&list.entries()), 2);
        // A status filter is about live rows.
        list.status = StatusFilter::Working;
        assert!(list.listing().live().is_empty());
        assert_eq!(headings(&list.entries()), 0);
    }

    #[test]
    fn an_empty_project_says_so_only_while_it_is_selected() {
        let mut list = Fixture::new(&["comet", "aurora"], vec![]);
        assert_eq!(list.entries(), [heading("comet", 0), heading("aurora", 0)]);
        list.selected = Some(ProjectName("aurora".into()));
        assert_eq!(
            list.entries(),
            [heading("comet", 0), heading("aurora", 0), Entry::Empty]
        );
        list.query = "anything";
        assert!(list.entries().is_empty());
    }

    #[test]
    fn the_outline_covers_one_project_from_heading_to_last_item() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![row("comet", 0), row("comet", 1), row("aurora", 2)],
        );
        let (comet, aurora) = (ProjectName("comet".into()), ProjectName("aurora".into()));
        assert_eq!(group_span(&list.entries(), &comet), Some(0..3));
        assert_eq!(group_span(&list.entries(), &aurora), Some(3..5));
        list.closed.insert("aurora".into());
        assert_eq!(group_span(&list.entries(), &aurora), Some(3..4));
        assert_eq!(
            group_span(&list.entries(), &ProjectName("gone".into())),
            None
        );
    }

    #[test]
    fn the_keyboard_steps_through_exactly_what_is_listed() {
        let mut list = Fixture::new(
            &["comet", "aurora"],
            vec![
                row("comet", 0),
                row("comet", 1),
                row("aurora", 2),
                row("aurora", 3),
            ],
        );
        list.rows[1].state = AgentState::Working;
        list.rows[3].archived = true;
        list.archived_open = true;
        assert_eq!(list.listing().live(), [list.id(1), list.id(0), list.id(2)]);
        assert_eq!(list.listing().shortcut(0), Some(list.id(1)));
        assert_eq!(list.listing().shortcut(2), Some(list.id(2)));
        assert_eq!(list.listing().shortcut(3), None, "the archive has none");
        list.closed.insert("comet".into());
        assert_eq!(list.listing().shortcut(0), Some(list.id(2)));
    }

    #[test]
    fn number_shortcuts_stop_at_nine() {
        let list = Fixture::new(&["comet"], (0..12).map(|n| row("comet", n)).collect());
        assert_eq!(list.listing().live().len(), 12);
        assert_eq!(list.listing().shortcut(8), Some(list.id(8)));
        assert_eq!(list.listing().shortcut(9), None);
    }

    #[test]
    fn batch_selection_includes_visible_archives_and_drops_them_on_collapse() {
        let mut list = Fixture::new(&["comet"], (0..4).map(|n| row("comet", n)).collect());
        list.rows[2].archived = true;
        list.rows[3].archived = true;
        list.selected = Some(ProjectName("comet".into()));
        let ids: Vec<_> = (0..4).map(|index| list.id(index)).collect();
        let mut order = |open| {
            list.archived_open = open;
            row_indices(&list.entries())
                .into_iter()
                .map(|index| ids[index].clone())
                .collect::<Vec<_>>()
        };
        let visible = order(true);
        assert_eq!(visible, ids);
        let mut selection = crate::folders::Selection::default();
        selection.anchor(&ids[1]);
        selection.range(&ids[3], &visible);
        assert_eq!(selection.targets(&visible), ids[1..]);
        assert!(crate::folders::valid_targets(
            &selection.targets(&visible),
            &visible
        ));
        selection.anchor(&ids[3]);
        selection.retain(&order(false));
        assert_eq!(selection.targets(&visible), ids[1..2]);
        // A hidden archived anchor must not extend the next range.
        selection.range(&ids[0], &visible);
        assert_eq!(selection.targets(&visible), ids[..1]);
        assert!(row_indices(&[Entry::SnoozedHeading(1), Entry::ArchivedHeading]).is_empty());
    }

    #[test]
    fn a_change_is_found_where_it_starts() {
        let before = [Entry::Row(0), Entry::Row(1), Entry::ArchivedHeading];
        assert_eq!(first_difference(&before, &before), None);
        assert_eq!(
            first_difference(
                &before,
                &[Entry::Row(0), Entry::Row(2), Entry::ArchivedHeading]
            ),
            Some(1)
        );
        assert_eq!(first_difference(&before, &before[..2]), Some(2), "shorter");
        assert_eq!(first_difference(&before[..1], &before), Some(1), "longer");
    }
}
