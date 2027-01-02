//! The session sidebar: `docs/ui.md` §3.2.
//!
//! Workspaces under the project they belong to, the way a file tree puts files
//! under a folder. The project was a line on every row before, which is a line
//! per row spent repeating what the heading above it already says, and it left
//! a reader scanning for "which project is this" with nowhere single to look.
//!
//! A row is its title and what is happening to it. Its branch only earns a
//! second line when it says something the title does not — which is when an
//! agent has checked out something else inside the worktree.
//!
//! A single flat highlight marks the current place, project or conversation.
//! All rows keep the same inset when the selection changes.
//!
//! The headings are themselves selectable, because a project is something the
//! reader picks *before* there is a conversation: choosing one and then "new
//! chat" is how a chat is started in it, and a heading that could only be read
//! would leave that flow with no way in.

use ginka_protocol::{ProjectName, PullRequestState, SessionId, WorkspaceId};
use ginka_ui::Tokens;
use ginka_ui::chrome::{self, Tone};
use ginka_ui::folders::{Destination, Selection};
use ginka_ui::moving::MoveTo;
use ginka_ui::workspace::{AgentState, ProjectRow, SessionRow};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex,
    spinner::Spinner, v_flex,
};
use std::rc::Rc;

/// Hover groups for the two kinds of row: a row's `…` shows while the pointer
/// is on it and while its menu is open. The
/// palette offers the same actions, so nothing is reachable by hover alone.
const PROJECT_ROW: &str = "project-row";
const SESSION_ROW: &str = "session-row";

/// The size a name is set in, whatever it names: a place, a project or a
/// conversation. Weight and colour tell them apart, not size.
const NAME_SIZE: f32 = 13.;

/// A translated picker label paired with an unambiguous action.
#[derive(Clone)]
struct FolderOption {
    title: SharedString,
    destination: Destination,
}

impl SelectItem for FolderOption {
    type Value = Destination;

    fn title(&self) -> SharedString {
        self.title.clone()
    }
    fn value(&self) -> &Destination {
        &self.destination
    }
}

/// A place to move a conversation to, as the picker words it.
#[derive(Clone)]
struct MoveOption {
    title: SharedString,
    place: MoveTo,
}

type MovePicker = Entity<SelectState<SearchableVec<MoveOption>>>;

impl SelectItem for MoveOption {
    type Value = MoveTo;

    fn title(&self) -> SharedString {
        self.title.clone()
    }
    fn value(&self) -> &MoveTo {
        &self.place
    }
}

/// Emitted when the user picks a row.
///
/// No payload: the shell reads the selection back through `selected_row`, so
/// there is one place that decides what "selected" means. The sidebar does not
/// know what the centre column does with it, and the shell does not know how
/// the sidebar is drawn.
pub enum SidebarEvent {
    Selected,
    /// A workspace was chosen that another window shows.
    Elsewhere(WorkspaceId),
    /// Give a workspace a window of its own.
    PopOut(WorkspaceId),
    /// Switch between the dark and the light theme.
    ToggleAppearance,
    /// A project was picked, and no workspace under it. The centre column has
    /// no conversation to show for that, which is exactly the point: it shows
    /// the home screen, aimed at this project.
    ProjectSelected,
    /// The reader asked for a project to be registered. The sidebar does not
    /// know how to pick a folder or how to reach the daemon; the shell does.
    AddProjectRequested,
    /// Open a project's name and folders for editing.
    EditProjectRequested {
        /// The project to edit.
        project: ProjectName,
    },
    /// Open what a project wants done in a new worktree.
    ProjectSetupRequested {
        /// The project to set up.
        project: ProjectName,
    },
    /// The reader named a branch for a new worktree in a project.
    CreateWorktree {
        /// The repository it is cut from.
        project: ProjectName,
        /// The branch to cut, or to check out when it exists.
        branch: String,
        /// The workspace it is stacked on, when it is.
        on: Option<WorkspaceId>,
    },
    /// The reader asked to start a new conversation. Where it runs is whatever
    /// is selected — a project, or the project of the selected workspace, or
    /// nothing at all, which is a scratch worktree. What that costs is the
    /// shell's to decide.
    NewChatRequested,
    /// The reader picked one of the places beside the projects: the inbox,
    /// the notes, the settings — or a project again.
    Open(Place),
    /// Keep a workspace at the top of its project's list, or stop.
    Pin {
        workspace: WorkspaceId,
        pinned: bool,
    },
    /// Persist a project-local folder's presentation state in app settings.
    FolderVisibility {
        /// Immutable project name owning the folder.
        project: ProjectName,
        /// Exact folder label.
        folder: String,
        /// Whether unpinned active members are hidden outside search.
        collapsed: bool,
    },
    /// Persist whether a project is closed to its heading.
    ProjectVisibility {
        /// Immutable project name.
        project: ProjectName,
        /// Whether its rows are hidden outside a search.
        collapsed: bool,
    },
    /// Set one pin state for a project-local selection atomically.
    PinMany {
        /// Project owning every target.
        project: ProjectName,
        /// Immutable ids in the displayed selection.
        workspaces: Vec<WorkspaceId>,
        /// Explicit state applied to every target.
        pinned: bool,
    },
    /// Set one archive state for a project-local selection atomically.
    ArchiveMany {
        /// Project owning every target.
        project: ProjectName,
        /// Immutable ids in the displayed selection.
        workspaces: Vec<WorkspaceId>,
        /// Explicit state applied to every target.
        archived: bool,
    },
    /// Hand the workspace's merge conflicts to an agent to resolve.
    ResolveConflicts {
        workspace: WorkspaceId,
    },
    /// Put a workspace aside until a time, or wake it.
    Snooze {
        workspace: WorkspaceId,
        until: Option<i64>,
    },
    /// Move a workspace to the archived section, or bring it back.
    Archive {
        workspace: WorkspaceId,
        archived: bool,
    },
    /// Give a conversation a title of the reader's own.
    Rename {
        session: SessionId,
        title: String,
    },
    /// Show a project under another name; blank goes back to its own.
    LabelProject {
        project: ProjectName,
        label: String,
    },
    /// Forget a project; its checkout and worktrees stay on disk.
    RemoveProject {
        project: ProjectName,
    },
    /// Carry a conversation on in another workspace.
    MoveSession {
        session: SessionId,
        /// Where it is, which keeps its files.
        from: WorkspaceId,
        to: MoveTo,
        /// What a worktree made for it is cut on.
        branch: String,
    },
    /// Forget a conversation, its transcript and checkpoints.
    RemoveSession {
        session: SessionId,
    },
    /// Delete an archived workspace's worktree.
    RemoveWorkspace {
        workspace: WorkspaceId,
    },
    /// Assign or clear a workspace’s project-local sidebar folder.
    SetFolder {
        /// The workspace to organize.
        workspace: WorkspaceId,
        /// A folder name, or `None` to ungroup.
        folder: Option<String>,
    },
    /// Move a validated project-local batch in one daemon transaction.
    SetFolders {
        /// The project owning every target.
        project: ProjectName,
        /// The exact selection captured when the picker opened.
        workspaces: Vec<WorkspaceId>,
        /// A folder name, or `None` to ungroup every target.
        folder: Option<String>,
    },
    /// Write a workspace's status note, or clear it with `None`.
    SetStatusNote {
        /// The workspace whose note changes.
        workspace: WorkspaceId,
        /// The note, or `None` to clear it.
        note: Option<String>,
    },
    /// Mute a project's notifications until a Unix second (`i64::MAX` for
    /// until lifted), or lift the mute with `None`.
    MuteProject {
        project: ProjectName,
        until: Option<i64>,
    },
    /// Put a project at another place in the sidebar.
    MoveProject {
        project: ProjectName,
        index: u32,
    },
}

/// What has been asked to be removed once and waits for the second click.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Removal {
    Project(ProjectName),
    Workspace(WorkspaceId),
    Session(SessionId),
}

/// Where the window is, as the sidebar offers it (`docs/ui.md` §3.2).
///
/// A project is a place; the inbox, the notes and the settings are the
/// others, each bringing a column of its own. MonoCode's navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// A project's sessions and conversations.
    Workspace,
    /// Every agent across projects, by what it needs from the reader.
    Board,
    /// Pull requests and issues, from the GitHub client.
    Inbox,
    /// The reader's markdown notes.
    Notes,
    /// Appearance and language.
    Settings,
}

impl EventEmitter<SidebarEvent> for SessionSidebar {}

pub struct SessionSidebar {
    /// Every registered project, in the daemon's order.
    projects: Vec<ProjectRow>,
    rows: Rc<[SessionRow]>,
    /// The workspace the centre column is showing, if it is showing one.
    ///
    /// By id rather than by index: rows are sorted by attention, so an index
    /// means nothing across a reload and keeping one would move the user's
    /// selection whenever an agent started somewhere else. By workspace rather
    /// than by branch, because the branch is the live one — an agent that
    /// checks out something else inside the worktree must not move the
    /// selection out from under the reader mid-answer.
    selected: Option<WorkspaceId>,
    /// Which workspaces this window shows itself.
    holds: ginka_ui::popout::Holds,
    /// Which project the next chat belongs to. Set by picking a heading, and
    /// by picking a row under one.
    selected_project: Option<ProjectName>,
    /// How many refreshes in a row have not listed the selected workspace.
    /// See [`SessionSidebar::set_rows`].
    unlisted: u8,
    archived_open: bool,
    /// Whether the rows put aside are shown.
    snoozed_open: bool,
    /// Whether the open row menu is offering snooze times.
    snoozing: bool,
    /// Whether the open project menu is choosing how long to mute for.
    muting: bool,
    collapsed_folders: ginka_core::settings::CollapsedWorkspaceFolders,
    /// Projects closed to their heading, by name.
    collapsed_projects: std::collections::BTreeSet<String>,
    /// The session list, virtualized (`AGENTS.md` rule 5): only the rows
    /// near the screen are laid out, however many sessions there are.
    session_list: ListState,
    /// What the list shows, one entry per item, as of the last frame.
    entries: Vec<ginka_ui::session_list::Entry>,
    /// The live rows' order as of the last frame, to see which moved.
    row_order: Vec<WorkspaceId>,
    /// Checked rows are independent of the conversation on screen.
    batch: Selection,
    selecting: bool,
    /// Immutable targets while a destination or its new name is being chosen.
    folder_targets: Vec<WorkspaceId>,
    /// Rows that moved, which way, and when: they slide into place over
    /// `ginka_ui::motion::REORDER`.
    moving:
        std::collections::HashMap<WorkspaceId, (ginka_ui::motion::Moved, std::time::Instant, u64)>,
    /// Counts moves, so each gets an animation of its own rather than one a
    /// row that moved before has already finished.
    moves: u64,
    /// The session-list search field, owned by the shell so its events can
    /// update this view without putting decision logic in the binary crate.
    search: Entity<InputState>,
    search_query: String,
    /// Whether a locally picked project path names the daemon's filesystem.
    /// The other machine this window is for, and why it cannot be reached.
    host: Option<(String, Option<String>)>,
    /// Which place the window is showing.
    place: Place,
    /// Whether the inbox has something unread. Known only once the GitHub
    /// client has been opened; the dot is never a guess.
    inbox_unread: bool,
    /// Which finished conversations this window has not shown yet.
    seen: ginka_ui::seen::Seen,
    /// Projects whose notifications are muted, and until when.
    muted: std::collections::BTreeMap<String, i64>,
    /// Which sessions are listed, by what they are doing.
    status: ginka_ui::workspace::StatusFilter,
    /// The row whose actions are open: MonoCode's session menu, drawn under
    /// the row rather than floating, so the list stays one column.
    menu_for: Option<WorkspaceId>,
    /// Where the pointer asked for the open row or project menu; `None` when
    /// its `…` did.
    menu_at: Option<Point<Pixels>>,
    /// The project whose menu is open in the sidebar.
    project_menu_for: Option<ProjectName>,
    /// The project being renamed, and the field its name is typed in.
    labelling: Option<(ProjectName, Entity<InputState>)>,
    /// The project a worktree is being added to, and the field its branch is
    /// typed in.
    branching: Option<(ProjectName, Entity<InputState>)>,
    /// The workspace that one is to be stacked on, when it is.
    branching_on: Option<WorkspaceId>,
    /// The conversation being renamed, and the field its title is typed in.
    renaming: Option<(WorkspaceId, SessionId, Entity<InputState>)>,
    /// The workspace whose status note is being written, and its field.
    noting: Option<(WorkspaceId, Entity<InputState>)>,
    /// The workspace whose sidebar folder is being edited, and its field.
    foldering: Option<(WorkspaceId, Entity<InputState>)>,
    /// The workspace choosing an existing folder or starting a new one.
    /// The conversation being moved, the workspace it is in, and where to.
    move_picker: Option<(SessionId, WorkspaceId, MovePicker)>,
    folder_picker: Option<(
        WorkspaceId,
        Entity<SelectState<SearchableVec<FolderOption>>>,
    )>,
    /// A project or archived workspace asked to be removed once; the
    /// second click removes it.
    removing: Option<Removal>,
}

impl SessionSidebar {
    pub fn new(rows: Vec<SessionRow>, search: Entity<InputState>, host: Option<String>) -> Self {
        Self {
            projects: Vec::new(),
            rows: rows.into(),
            selected: None,
            holds: Default::default(),
            selected_project: None,
            unlisted: 0,
            archived_open: false,
            snoozed_open: false,
            snoozing: false,
            muting: false,
            collapsed_folders: Default::default(),
            collapsed_projects: Default::default(),
            session_list: ListState::new(0, ListAlignment::Top, px(600.)),
            entries: Vec::new(),
            row_order: Vec::new(),
            batch: Selection::default(),
            selecting: false,
            folder_targets: Vec::new(),
            moving: std::collections::HashMap::new(),
            moves: 0,
            search,
            search_query: String::new(),
            host: host.map(|name| (name, None)),
            place: Place::Workspace,
            inbox_unread: false,
            seen: ginka_ui::seen::Seen::default(),
            muted: std::collections::BTreeMap::new(),
            status: ginka_ui::workspace::StatusFilter::All,
            menu_for: None,
            menu_at: None,
            project_menu_for: None,
            labelling: None,
            branching: None,
            branching_on: None,
            renaming: None,
            noting: None,
            foldering: None,
            folder_picker: None,
            move_picker: None,
            removing: None,
        }
    }

    /// Restore project-local folder visibility from the app's settings.
    pub fn set_collapsed_folders(
        &mut self,
        folders: ginka_core::settings::CollapsedWorkspaceFolders,
        cx: &mut Context<Self>,
    ) {
        self.collapsed_folders = folders;
        cx.notify();
    }

    /// Restore which projects are closed from the app's settings.
    pub fn set_collapsed_projects(
        &mut self,
        projects: std::collections::BTreeSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.collapsed_projects = projects;
        cx.notify();
    }

    /// Close a project to its heading, or open it, and have that remembered.
    fn set_project_collapsed(
        &mut self,
        project: &ProjectName,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let changed = if collapsed {
            self.collapsed_projects.insert(project.0.clone())
        } else {
            self.collapsed_projects.remove(&project.0)
        };
        if changed {
            cx.emit(SidebarEvent::ProjectVisibility {
                project: project.clone(),
                collapsed,
            });
            cx.notify();
        }
    }

    /// What the list shows right now, which is also what the keyboard steps
    /// through (`ginka_ui::session_list`).
    fn listing(&self) -> ginka_ui::session_list::Listing<'_> {
        ginka_ui::session_list::Listing {
            projects: &self.projects,
            rows: &self.rows,
            selected: self.selected_project.as_ref(),
            query: &self.search_query,
            status: self.status,
            archived_open: self.archived_open,
            snoozed_open: self.snoozed_open,
            folders: &self.collapsed_folders,
            closed: &self.collapsed_projects,
        }
    }

    /// What a project is called: the reader's name for it, or its key.
    pub fn project_title(&self, project: &str) -> SharedString {
        self.projects
            .iter()
            .find(|row| row.name.0 == project)
            .map(|row| row.label.clone())
            .unwrap_or_else(|| project.to_string().into())
    }

    /// The listed rows a batch may hold: the selected project's own.
    fn batch_order(&self) -> Vec<WorkspaceId> {
        self.selected_project
            .as_ref()
            .map(|project| ginka_ui::folders::within(project, &self.row_order))
            .unwrap_or_default()
    }

    /// Whether `row` is one the current batch may pick up.
    fn in_batch_project(&self, row: &WorkspaceId) -> bool {
        row.parts()
            .is_some_and(|(project, _)| Some(&project) == self.selected_project.as_ref())
    }

    /// Apply the current conversation query from the search input.
    pub fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.search_query != query {
            self.search_query = query;
            cx.notify();
        }
    }

    /// Replace the rows after a refresh.
    ///
    /// A selection whose workspace is no longer listed is dropped, but only
    /// once a second refresh agrees it is gone: a workspace this window has
    /// just created is selected before the listing that first mentions it, and
    /// dropping it there would take the reader out of the chat they just
    /// started. Two refreshes in a row without it means the worktree was
    /// removed, and the window falls back to the home screen rather than to
    /// whatever row is now first — that would be a conversation nobody asked
    /// for.
    pub fn set_rows(&mut self, rows: Vec<SessionRow>, cx: &mut Context<Self>) {
        // A row's title or state can change its height where the list is not
        // looking; the rows on screen are laid out again anyway.
        self.session_list.remeasure();
        self.seen.observe(&rows);
        self.rows = rows.into();
        // What is on screen is being read: its latest ending is seen.
        if self.place == Place::Workspace
            && let Some(row) = self
                .selected
                .as_ref()
                .and_then(|selected| self.rows.iter().find(|row| &row.workspace == selected))
        {
            self.seen.mark_seen(row);
        }
        // So is that of one in a window of its own.
        for row in self.rows.iter() {
            if !self.holds.here(&row.workspace) {
                self.seen.mark_seen(row);
            }
        }
        match &self.selected {
            Some(selected) if !self.rows.iter().any(|row| &row.workspace == selected) => {
                self.unlisted += 1;
                if self.unlisted > 1 {
                    self.selected = None;
                    self.unlisted = 0;
                }
            }
            _ => self.unlisted = 0,
        }
        cx.notify();
    }

    /// Which workspaces this window shows itself.
    pub fn holds(&self) -> &ginka_ui::popout::Holds {
        &self.holds
    }

    /// Say which workspaces this window shows itself. Choosing another is
    /// announced as [`SidebarEvent::Elsewhere`] and selects nothing.
    pub fn set_holds(&mut self, holds: ginka_ui::popout::Holds, cx: &mut Context<Self>) {
        self.holds = holds;
        cx.notify();
    }

    /// Which projects' notifications are muted, for the project menus.
    pub fn set_muted(
        &mut self,
        muted: std::collections::BTreeMap<String, i64>,
        cx: &mut Context<Self>,
    ) {
        if self.muted != muted {
            self.muted = muted;
            cx.notify();
        }
    }

    /// Say why the other machine cannot be reached, or that it can.
    pub fn set_trouble(&mut self, trouble: Option<String>, cx: &mut Context<Self>) {
        if let Some((_, said)) = &mut self.host
            && *said != trouble
        {
            *said = trouble;
            cx.notify();
        }
    }

    /// Replace the projects after a refresh.
    pub fn set_projects(&mut self, projects: Vec<ProjectRow>, cx: &mut Context<Self>) {
        // A project removed — here or from another window — is no longer
        // somewhere the rail can be.
        if self
            .selected_project
            .as_ref()
            .is_some_and(|selected| !projects.iter().any(|project| &project.name == selected))
        {
            self.selected_project = None;
        }
        self.projects = projects;
        cx.notify();
    }

    /// How many projects are registered.
    pub fn project_count(&self) -> usize {
        self.projects.len()
    }

    pub fn selected_row(&self) -> Option<&SessionRow> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().find(|row| &row.workspace == selected)
    }

    /// The workspace the centre column is showing, whether or not a refresh
    /// has listed it yet.
    pub fn selection(&self) -> Option<&WorkspaceId> {
        self.selected.as_ref()
    }

    /// Which project a new chat would belong to.
    pub fn selected_project(&self) -> Option<&ProjectName> {
        self.selected_project.as_ref()
    }

    /// Which place the window is showing.
    pub fn place(&self) -> Place {
        self.place
    }

    /// Say which place the window is showing, without announcing it.
    pub fn set_place(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.place != place {
            self.place = place;
            cx.notify();
        }
    }

    /// Say whether the inbox has anything unread, for the dot beside it.
    #[cfg_attr(not(feature = "github"), allow(dead_code))]
    pub fn set_inbox_unread(&mut self, unread: bool, cx: &mut Context<Self>) {
        if self.inbox_unread != unread {
            self.inbox_unread = unread;
            cx.notify();
        }
    }

    /// Go to a place, and tell the shell.
    fn open(&mut self, place: Place, cx: &mut Context<Self>) {
        self.set_place(place, cx);
        cx.emit(SidebarEvent::Open(place));
    }

    /// One of the fixed places in the sidebar: an icon and a word, lit while it
    /// is the one on screen.
    fn place_row(
        &self,
        place: Place,
        icon: Icon,
        label: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx);
        let on = self.place == place;
        h_flex()
            .id(SharedString::from(format!("place:{place:?}")))
            .w_full()
            .px_2()
            .h(px(30.))
            .gap_2p5()
            .items_center()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .when(on, |this| this.bg(tokens.colors().sidebar_selection()))
            .when(!on, |this| {
                this.hover(|this| this.bg(tokens.colors().sidebar_hover()))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.open(place, cx)))
            .child(icon.size_4().text_color(if on {
                tokens.colors().text_primary
            } else {
                tokens.colors().text_muted
            }))
            .child(
                div()
                    .flex_1()
                    .text_size(px(NAME_SIZE))
                    .text_color(tokens.colors().text_primary)
                    .child(label),
            )
            .when(place == Place::Inbox && self.inbox_unread, |this| {
                this.child(div().size(px(7.)).rounded_full().bg(tokens.colors().accent))
            })
    }

    /// The rows as they stand, for the palette to offer.
    pub fn rows(&self) -> &[SessionRow] {
        &self.rows
    }

    /// The same rows to hold on to while drawing with them, which copies
    /// nothing.
    pub fn shared_rows(&self) -> Rc<[SessionRow]> {
        self.rows.clone()
    }

    /// Select a workspace by name, which is how the palette switches to one.
    pub fn select_workspace(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
        if !self.holds.here(workspace) {
            cx.emit(SidebarEvent::Elsewhere(workspace.clone()));
            return;
        }
        self.batch.anchor(workspace);
        if self.selected.as_ref() == Some(workspace) && self.place == Place::Workspace {
            return;
        }
        self.place = Place::Workspace;
        self.adopt_workspace(workspace.clone(), cx);
        if let Some(row) = self.rows.iter().find(|row| &row.workspace == workspace) {
            self.seen.mark_seen(row);
        }
        cx.emit(SidebarEvent::Selected);
    }

    /// Select the conversation after (or before) the selected one in the
    /// list as it is shown — filtered and sorted — wrapping at the ends.
    pub fn select_adjacent(&mut self, forward: bool, cx: &mut Context<Self>) {
        // One in another window is passed over: choosing it moves nothing
        // here, so the next step would stop at it again.
        let mut visible = self.listing().live();
        visible.retain(|workspace| self.holds.here(workspace));
        if let Some(next) =
            ginka_ui::workspace::adjacent_session(&visible, self.selected.as_ref(), forward)
        {
            self.select_workspace(&next, cx);
        }
    }

    /// Select one of the first nine conversations the list shows. Only rows on
    /// screen have a number: a chord must never pick one the reader cannot see.
    pub fn select_shortcut(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(workspace) = self.listing().shortcut(index) else {
            return;
        };
        self.select_workspace(&workspace, cx);
    }

    /// Move the selection without announcing it.
    ///
    /// For the shell adopting a workspace it has just started a chat in: the
    /// announcement is what clears the transcript, and clearing the one that
    /// was just created is not what "select this" meant here.
    pub fn adopt_workspace(&mut self, workspace: WorkspaceId, cx: &mut Context<Self>) {
        let previous_project = self.selected_project.clone();
        self.selected_project = self
            .rows
            .iter()
            .find(|row| row.workspace == workspace)
            .map(|row| ProjectName(row.origin.to_string()))
            .or_else(|| {
                // A workspace id is `<project>/<name>`, so the project is
                // known even before the refresh that lists the row.
                workspace
                    .0
                    .split_once('/')
                    .map(|(project, _)| ProjectName(project.to_string()))
            });
        if self.selected_project != previous_project {
            self.batch = Selection::default();
            self.selecting = false;
            self.folder_picker = None;
            self.move_picker = None;
            self.foldering = None;
            self.folder_targets.clear();
        }
        self.batch.anchor(&workspace);
        self.selected = Some(workspace);
        self.unlisted = 0;
        cx.notify();
    }

    /// Pick a project, and nothing in it.
    pub fn select_project(&mut self, project: ProjectName, cx: &mut Context<Self>) {
        self.place = Place::Workspace;
        self.set_project_collapsed(&project, false, cx);
        self.aim_at(Some(project), cx);
        cx.emit(SidebarEvent::ProjectSelected);
    }

    /// Aim the next chat at a project — or at none — without announcing it.
    ///
    /// For the shell, which is where the decision came from: announcing it
    /// back would have the shell answer its own message.
    pub fn aim_at(&mut self, project: Option<ProjectName>, cx: &mut Context<Self>) {
        self.selected = None;
        self.unlisted = 0;
        self.selected_project = project;
        self.batch = Selection::default();
        self.selecting = false;
        self.folder_picker = None;
        self.move_picker = None;
        self.foldering = None;
        self.folder_targets.clear();
        cx.notify();
    }

    /// Finding a conversation, narrowing the list, picking several rows and
    /// starting a new chat share one line.
    ///
    /// It is the first thing in the column because a new conversation is the
    /// first thing a reader does here, and a control they have to find inside
    /// the last conversation is a control they do not find.
    /// Which machine this window is for. Nothing else in it says so, and two
    /// windows onto the same project would otherwise look the same.
    fn host_row(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (name, trouble) = self.host.as_ref()?;
        let tokens = Tokens::sidebar(cx);
        Some(
            v_flex()
                .id("window-host")
                .mx_2()
                .mb_1()
                .px_2()
                .py_1()
                .gap_0p5()
                .rounded(px(tokens.radius.control))
                .bg(tokens.colors().tray())
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Icon::new(IconName::Globe)
                                .size_3p5()
                                .text_color(tokens.colors().accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(tokens.colors().text_primary)
                                .child(rust_i18n::t!("sidebar.host", name = name).to_string()),
                        ),
                )
                .children(trouble.clone().map(|why| {
                    div()
                        .text_xs()
                        .text_color(tokens.colors().status_error)
                        .child(why)
                })),
        )
    }

    fn search_row(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx).clone();
        let focused = self
            .search
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let filtering = self.status != ginka_ui::workspace::StatusFilter::All;
        h_flex()
            .h(px(36.))
            .mx_2()
            .pl_2()
            .pr_1()
            .gap_1()
            .items_center()
            .rounded(px(tokens.radius.control))
            .border_1()
            .when(tokens.colors().light(), |field| {
                field.bg(tokens.colors().lifted())
            })
            .border_color(if focused {
                tokens.colors().accent.opacity(0.55)
            } else if tokens.colors().light() {
                tokens.colors().border_subtle
            } else {
                gpui::transparent_black()
            })
            .child(
                h_flex()
                    .id("focus-sidebar-search")
                    .h_full()
                    .flex_shrink_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.search.read(cx).focus_handle(cx).focus(window, cx);
                    }))
                    .child(Icon::new(IconName::Search).size_4().text_color(if focused {
                        tokens.colors().accent
                    } else {
                        tokens.colors().text_muted
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.search).appearance(false)),
            )
            .when(!self.search_query.is_empty(), |this| {
                this.child(
                    Button::new("clear-session-search")
                        .ghost()
                        .small()
                        .icon(IconName::Close)
                        .tooltip(rust_i18n::t!("sidebar.search.clear").to_string())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search
                                .update(cx, |search, cx| search.set_value("", window, cx));
                            this.search.read(cx).focus_handle(cx).focus(window, cx);
                        })),
                )
            })
            .when(tokens.colors().light(), |row| {
                row.child(
                    div()
                        .w(px(1.))
                        .h(px(14.))
                        .flex_shrink_0()
                        .bg(tokens.colors().border_subtle),
                )
            })
            .child(
                Button::new("session-status-filter")
                    .ghost()
                    .small()
                    .icon(Icon::empty().path(ginka_ui::assets::icon::FILTER))
                    .selected(filtering)
                    // Named only while it hides something: a list that is
                    // shorter than it should be has to say why.
                    .when(filtering, |this| this.label(self.status.label()))
                    .tooltip(
                        rust_i18n::t!("sidebar.filter", status = self.status.label()).to_string(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.status = this.status.next();
                        cx.notify();
                    })),
            )
            .when(self.selected_project.is_some(), |this| {
                this.child(self.selection_toggle(cx))
            })
            .child(
                Button::new("new-chat")
                    .ghost()
                    .small()
                    .icon(Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN))
                    .tooltip(rust_i18n::t!("sidebar.new_chat").to_string())
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::NewChatRequested);
                    })),
            )
    }

    /// A small muted label over a run of rows.
    fn section(&self, label: String, cx: &App) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx);
        bgpui_kit::section_label(label, &tokens.as_shared())
    }

    /// The `Projects` label, with the way to add one beside it.
    ///
    /// Next to the heading rather than only in the empty state: a reader with
    /// one project registered wants the second one added from the same place,
    /// and an empty state is by definition not there any more once they do.
    fn projects_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx);
        h_flex()
            .w_full()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .child(self.section(rust_i18n::t!("sidebar.projects").to_string(), cx)),
            )
            .child(
                div()
                    .id("add-project")
                    .px_2()
                    .pt_3()
                    .pb_1()
                    .cursor_pointer()
                    .child(
                        Icon::new(IconName::Plus)
                            .size_3p5()
                            .text_color(tokens.colors().text_muted),
                    )
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::AddProjectRequested);
                    })),
            )
    }

    /// The heading a project's workspaces hang under, and the way to aim a new
    /// chat at it.
    fn project_header(
        &self,
        project: ProjectName,
        label: SharedString,
        index: usize,
        count: usize,
        sessions: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx).clone();
        // An open conversation takes the highlight from its project.
        let selected = self.place == Place::Workspace
            && self.selected.is_none()
            && self.selected_project.as_ref() == Some(&project);
        if let Some((_, field)) = self
            .labelling
            .as_ref()
            .filter(|(labelling, _)| labelling == &project)
        {
            return div()
                .w_full()
                .px_1()
                .py_0p5()
                .child(ginka_ui::field::input(field))
                .into_any_element();
        }
        let menu_open = self.project_menu_for.as_ref() == Some(&project);
        let menu = menu_open.then(|| {
            if self.muting {
                let mut times = Vec::new();
                for choice in ginka_ui::notify::MuteFor::CHOICES {
                    let mute = project.clone();
                    let label = match choice {
                        ginka_ui::notify::MuteFor::Hours(hours) => {
                            rust_i18n::t!("sidebar.action.mute_hours", hours = hours).to_string()
                        }
                        ginka_ui::notify::MuteFor::UntilResumed => {
                            rust_i18n::t!("sidebar.action.mute_forever").to_string()
                        }
                    };
                    times.push(
                        menu_item(
                            &tokens,
                            format!("project-mute:{}:{choice:?}", project.0),
                            Icon::new(IconName::Bell),
                            label,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.project_menu_for = None;
                            this.muting = false;
                            cx.emit(SidebarEvent::MuteProject {
                                project: mute.clone(),
                                until: Some(choice.until(chrono::Utc::now().timestamp())),
                            });
                        })),
                    );
                }
                return floating_menu(
                    &tokens,
                    self.menu_at,
                    vec![times],
                    cx.listener(|this, _, _, cx| {
                        this.project_menu_for = None;
                        this.muting = false;
                        cx.notify();
                    }),
                )
                .into_any_element();
            }
            let mut groups = Vec::new();
            let (rename, up, down) = (project.clone(), project.clone(), project.clone());
            let current = label.clone();
            let mut items = Vec::new();
            if self.has_worktrees(&project) {
                let branch = project.clone();
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-worktree:{}", project.0),
                        Icon::empty().path(ginka_ui::assets::icon::WORKTREE),
                        rust_i18n::t!("sidebar.worktree.new").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.start_branching(branch.clone(), None, window, cx)
                    })),
                );
            }
            items.push(
                menu_item(
                    &tokens,
                    format!("project-rename:{}", project.0),
                    Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN),
                    rust_i18n::t!("sidebar.action.rename").to_string(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.project_menu_for = None;
                    this.start_labelling(rename.clone(), current.clone(), window, cx)
                })),
            );
            let edit = project.clone();
            items.push(
                menu_item(
                    &tokens,
                    format!("project-folders:{}", project.0),
                    Icon::new(IconName::Folder),
                    rust_i18n::t!("sidebar.action.edit_folders").to_string(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.project_menu_for = None;
                    cx.emit(SidebarEvent::EditProjectRequested {
                        project: edit.clone(),
                    });
                })),
            );
            if self.has_worktrees(&project) {
                let setup = project.clone();
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-setup:{}", project.0),
                        Icon::empty().path(ginka_ui::assets::icon::HAMMER),
                        rust_i18n::t!("sidebar.action.setup").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.project_menu_for = None;
                        cx.emit(SidebarEvent::ProjectSetupRequested {
                            project: setup.clone(),
                        });
                    })),
                );
            }
            groups.push(std::mem::take(&mut items));
            if index > 0 {
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-up:{}", project.0),
                        Icon::new(IconName::ArrowUp),
                        rust_i18n::t!("sidebar.action.move_up").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.project_menu_for = None;
                        cx.emit(SidebarEvent::MoveProject {
                            project: up.clone(),
                            index: index as u32 - 1,
                        });
                    })),
                );
            }
            if index + 1 < count {
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-down:{}", project.0),
                        Icon::new(IconName::ArrowDown),
                        rust_i18n::t!("sidebar.action.move_down").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.project_menu_for = None;
                        cx.emit(SidebarEvent::MoveProject {
                            project: down.clone(),
                            index: index as u32 + 1,
                        });
                    })),
                );
            }
            groups.push(items);
            // A project's mute: how long, chosen in the menu's place, or the
            // way back once it is on.
            let mut items = Vec::new();
            let now = chrono::Utc::now().timestamp();
            if ginka_ui::notify::muted(&self.muted, &project.0, now) {
                let unmute = project.clone();
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-unmute:{}", project.0),
                        Icon::new(IconName::Bell),
                        rust_i18n::t!("sidebar.action.unmute").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.project_menu_for = None;
                        cx.emit(SidebarEvent::MuteProject {
                            project: unmute.clone(),
                            until: None,
                        });
                    })),
                );
            } else {
                items.push(
                    menu_item(
                        &tokens,
                        format!("project-mute:{}", project.0),
                        Icon::new(IconName::Bell),
                        rust_i18n::t!("sidebar.action.mute").to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.muting = true;
                        cx.notify();
                    })),
                );
            }
            groups.push(items);
            let mut items = Vec::new();
            // Forgetting is not deleting: the checkout stays, and adding the
            // folder again brings the project back. Still asked twice, since
            // its conversations go from the rail with it.
            let armed = self.removing == Some(Removal::Project(project.clone()));
            let remove = project.clone();
            items.push(
                losing_item(
                    &tokens,
                    format!("project-remove:{}", project.0),
                    if armed {
                        rust_i18n::t!("sidebar.action.remove_project.confirm").to_string()
                    } else {
                        rust_i18n::t!("sidebar.action.remove_project").to_string()
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if armed {
                        this.removing = None;
                        this.project_menu_for = None;
                        cx.emit(SidebarEvent::RemoveProject {
                            project: remove.clone(),
                        });
                    } else {
                        this.removing = Some(Removal::Project(remove.clone()));
                    }
                    cx.notify();
                })),
            );
            groups.push(items);
            floating_menu(
                &tokens,
                self.menu_at,
                groups,
                cx.listener(|this, _, _, cx| {
                    this.project_menu_for = None;
                    this.removing = None;
                    cx.notify();
                }),
            )
            .into_any_element()
        });
        let branch_field = self
            .branching
            .as_ref()
            .filter(|(branching, _)| branching == &project && self.branching_on.is_none())
            .map(|(_, field)| field.clone());
        v_flex()
            .w_full()
            .child(self.project_row(project, label, selected, sessions, menu, cx))
            .children(branch_field.map(|field| {
                div()
                    .w_full()
                    .px_1()
                    .py_0p5()
                    .child(ginka_ui::field::input(&field))
            }))
            .into_any_element()
    }

    /// One project's heading: its square, its name, and — closed — how many
    /// conversations are behind it.
    fn project_row(
        &self,
        project: ProjectName,
        label: SharedString,
        selected: bool,
        sessions: usize,
        menu: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx).clone();
        let menu_open = menu.is_some();
        let collapsed = self.listing().is_closed(&project.0);
        let narrowed = self.listing().is_narrowed();
        let (toggle, fold, branch) = (project.clone(), project.clone(), project.clone());
        let pointed = project.clone();
        let worktrees = self.has_worktrees(&project);
        h_flex()
            .id(SharedString::from(format!("project:{}", project.0)))
            .group(PROJECT_ROW)
            .w_full()
            .pl_2()
            .pr_1()
            .h(px(32.))
            .gap_2()
            .items_center()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .when(selected, |this| {
                this.bg(tokens.colors().sidebar_selection())
            })
            .when(!selected, |this| {
                this.hover(|this| this.bg(tokens.colors().sidebar_hover()))
            })
            .child(chrome::project_mark(&project.0, &label, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(NAME_SIZE))
                    .font_medium()
                    .text_color(tokens.colors().text_primary)
                    .truncate()
                    .child(label),
            )
            .when(collapsed && sessions > 0, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(sessions.to_string()),
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.close_row_menu();
                    this.muting = false;
                    this.removing = None;
                    this.menu_at = Some(event.position);
                    this.project_menu_for = Some(pointed.clone());
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.select_project(project.clone(), cx)))
            .child(
                div()
                    .id(SharedString::from(format!("project-menu:{}", toggle.0)))
                    .flex_shrink_0()
                    .p_1()
                    .rounded(px(tokens.radius.mark))
                    .cursor_pointer()
                    .when(!menu_open, |this| {
                        this.opacity(0.)
                            .group_hover(PROJECT_ROW, |this| this.opacity(1.))
                    })
                    .when(menu_open, |this| this.bg(tokens.colors().row_active()))
                    .hover(|this| this.bg(tokens.colors().row_active()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.muting = false;
                        this.menu_at = None;
                        this.project_menu_for = if this.project_menu_for.as_ref() == Some(&toggle) {
                            None
                        } else {
                            Some(toggle.clone())
                        };
                        cx.notify();
                    }))
                    .child(
                        Icon::new(IconName::Ellipsis)
                            .size_3p5()
                            .text_color(tokens.colors().text_muted),
                    )
                    .children(menu),
            )
            // Always drawn, unlike the `…`: the way to a second agent in a
            // project should not have to be found with the pointer.
            .when(worktrees, |this| {
                this.child(
                    Button::new(SharedString::from(format!("project-new:{}", branch.0)))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::Plus).text_color(tokens.colors().text_muted))
                        .tooltip(rust_i18n::t!("sidebar.worktree.new").to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.start_branching(branch.clone(), None, window, cx);
                        })),
                )
            })
            .child(
                Button::new(SharedString::from(format!("project-fold:{}", fold.0)))
                    .ghost()
                    .xsmall()
                    .disabled(narrowed)
                    .icon(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .text_color(tokens.colors().text_muted),
                    )
                    .tooltip(
                        rust_i18n::t!(if collapsed {
                            "sidebar.project.expand"
                        } else {
                            "sidebar.project.collapse"
                        })
                        .to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_project_collapsed(&fold, !collapsed, cx);
                    })),
            )
    }

    /// Start renaming a project in the sidebar, with its name in a focused field.
    fn start_labelling(
        &mut self,
        project: ProjectName,
        current: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_value(current.to_string(), window, cx);
            state
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let label = field.read(cx).value().trim().to_string();
                if let Some((project, _)) = this.labelling.take() {
                    cx.emit(SidebarEvent::LabelProject { project, label });
                }
                cx.notify();
            }
            InputEvent::Blur => {
                this.labelling = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        self.project_menu_for = None;
        self.labelling = Some((project, field));
        cx.notify();
    }

    /// The project a row hangs under, once the daemon has listed it.
    pub fn project(&self, name: &str) -> Option<&ProjectRow> {
        self.projects.iter().find(|project| project.name.0 == name)
    }

    /// Whether a worktree can be cut in this project.
    fn has_worktrees(&self, project: &ProjectName) -> bool {
        self.project(&project.0)
            .is_some_and(|project| project.kind == ginka_protocol::model::ProjectKind::Git)
    }

    /// Ask for the branch of a new worktree, in a focused field under the
    /// project's heading, or under the row it is to be stacked on.
    fn start_branching(
        &mut self,
        project: ProjectName,
        on: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("sidebar.worktree.placeholder").to_string())
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let branch = ginka_ui::workspace::branch_from_input(&field.read(cx).value());
                if let Some((project, _)) = this.branching.take()
                    && let Some(branch) = branch
                {
                    let on = this.branching_on.take();
                    cx.emit(SidebarEvent::CreateWorktree {
                        project,
                        branch,
                        on,
                    });
                }
                cx.notify();
            }
            // Only this field's own: opening another blurs this one.
            InputEvent::Blur
                if this
                    .branching
                    .as_ref()
                    .is_some_and(|(_, open)| *open == field) =>
            {
                this.branching = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        self.project_menu_for = None;
        self.branching = Some((project, field));
        self.branching_on = on;
        cx.notify();
    }

    /// The status pill, or the relative time when nothing is running.
    fn status(&self, row: &SessionRow, cx: &App) -> impl IntoElement {
        let tokens = Tokens::sidebar(cx);
        h_flex()
            .flex_shrink_0()
            .gap_1p5()
            .items_center()
            .when_some(row.state.label(), |this, label| {
                // A turning ring is running; a word on its own colour is
                // waiting. The shape tells them apart as well (§6.4).
                if row.state == AgentState::Working {
                    this.child(
                        Spinner::new()
                            .xsmall()
                            .color(tokens.colors().status_working),
                    )
                } else {
                    this.child(chrome::dotted(label, Tone::Attention, cx))
                }
            })
            .when(row.state.label().is_none(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(row.age.clone()),
                )
            })
    }

    /// The row's pull request as its state's mark: green while open, muted
    /// as a draft, the accent once merged, red when closed. It opens the pull
    /// request, and says which one it is on hover.
    fn pull_request_mark(
        &self,
        index: usize,
        row: &SessionRow,
        cx: &App,
    ) -> Option<impl IntoElement + use<>> {
        let pull_request = row.pull_request.clone()?;
        let path = row.pull_request_icon()?;
        let tokens = Tokens::sidebar(cx);
        let (color, label) = match pull_request.state {
            PullRequestState::Open => (
                tokens.colors().status_done,
                rust_i18n::t!("sidebar.pull_request.open", number = pull_request.number),
            ),
            PullRequestState::Draft => (
                tokens.colors().text_muted,
                rust_i18n::t!("sidebar.pull_request.draft", number = pull_request.number),
            ),
            PullRequestState::Merged => (
                tokens.colors().accent,
                rust_i18n::t!("sidebar.pull_request.merged", number = pull_request.number),
            ),
            PullRequestState::Closed => (
                tokens.colors().status_error,
                rust_i18n::t!("sidebar.pull_request.closed", number = pull_request.number),
            ),
        };
        let label = SharedString::from(label.to_string());
        let url = pull_request.url;
        Some(
            div()
                .id(("session-pull-request", index))
                .flex_shrink_0()
                .rounded(px(tokens.radius.mark))
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_active()))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                })
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.open_url(&url);
                })
                .child(Icon::empty().path(path).size_3p5().text_color(color)),
        )
    }

    fn session_row(
        &self,
        index: usize,
        row: &SessionRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let menu_open = self.menu_for.as_ref() == Some(&row.workspace);
        let pointed = row.workspace.clone();
        let actions = menu_open.then(|| self.row_actions(row, cx));
        let folder_controls = self.folder_controls(row, cx);
        let tokens = Tokens::sidebar(cx);
        // One thing is lit at a time: with a place on screen, the conversation
        // is not what the reader is looking at.
        let selected =
            self.place == Place::Workspace && self.selected.as_ref() == Some(&row.workspace);
        let workspace = row.workspace.clone();
        let rename_field = self
            .renaming
            .as_ref()
            .filter(|(renaming, _, _)| renaming == &row.workspace)
            .map(|(_, _, field)| field.clone());

        let note_field = self
            .noting
            .as_ref()
            .filter(|(noting, _)| noting == &row.workspace)
            .map(|(_, field)| field.clone());

        let stack_field = self
            .branching
            .as_ref()
            .filter(|_| self.branching_on.as_ref() == Some(&row.workspace))
            .map(|(_, field)| field.clone());

        let menu_workspace = row.workspace.clone();
        let check_workspace = row.workspace.clone();
        let checked = self.batch.contains(&row.workspace);
        let checkout = ginka_ui::workspace::Checkout::of(row, self.project(&row.origin));
        // What would otherwise be a second line: selecting a row must not push
        // the ones under it down.
        let checkout_hint = match row.session {
            Some(_) => checkout.label(),
            None => {
                rust_i18n::t!("sidebar.checkout.empty", checkout = checkout.label()).to_string()
            }
        };
        let checkout_hint = [
            Some(checkout_hint),
            (!row.branch.is_empty()).then(|| row.branch.to_string()),
            row.divergence(),
            Some(row.path.display().to_string()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");

        v_flex().w_full().child(
            v_flex()
                .id(("session", index))
                .group(SESSION_ROW)
                .w_full()
                .pl_2p5()
                .pr_2()
                .py(px(7.))
                .gap_0p5()
                .rounded(px(tokens.radius.control))
                .when(selected, |this| {
                    this.bg(tokens.colors().sidebar_selection())
                })
                .when(checked && !selected, |this| {
                    this.bg(tokens.colors().row_active())
                })
                .when(!selected && !checked, |this| {
                    this.hover(|this| this.bg(tokens.colors().sidebar_hover()))
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.close_row_menu();
                        this.project_menu_for = None;
                        this.menu_at = Some(event.position);
                        this.menu_for = Some(pointed.clone());
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.modifiers().shift && this.in_batch_project(&workspace) {
                        this.batch.range(&workspace, &this.batch_order());
                        this.selecting = true;
                        cx.notify();
                    } else if this.selecting && this.in_batch_project(&workspace) {
                        this.batch.toggle(&workspace);
                        cx.notify();
                    } else {
                        this.batch = Selection::default();
                        this.select_workspace(&workspace, cx);
                    }
                }))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .when(
                            self.selecting && self.in_batch_project(&row.workspace),
                            |this| {
                                this.child(
                                    Button::new(("workspace-check", index))
                                        .ghost()
                                        .small()
                                        .selected(checked)
                                        .label(if checked { "✓" } else { "□" })
                                        .accessibility_label(
                                            rust_i18n::t!(
                                                if checked {
                                                    "sidebar.selection.uncheck"
                                                } else {
                                                    "sidebar.selection.check"
                                                },
                                                name = row.title.to_string()
                                            )
                                            .to_string(),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.batch.toggle(&check_workspace);
                                            cx.notify();
                                        })),
                                )
                            },
                        )
                        // What the row is, before what it is called: with no
                        // conversation yet its title is only a folder's name.
                        .child(
                            div()
                                .id(("session-checkout", index))
                                .flex_shrink_0()
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(checkout_hint.clone())
                                        .build(window, cx)
                                })
                                .child(
                                    checkout
                                        .icon()
                                        .size_3p5()
                                        .text_color(tokens.colors().text_muted),
                                ),
                        )
                        .child(match rename_field {
                            Some(field) => div()
                                .flex_1()
                                .min_w_0()
                                .child(ginka_ui::field::input(&field))
                                .into_any_element(),
                            None => div()
                                .flex_1()
                                .text_size(px(NAME_SIZE))
                                .when(selected, |this| this.font_medium())
                                .text_color(if selected {
                                    tokens.colors().text_primary
                                } else {
                                    tokens.colors().text_secondary
                                })
                                .truncate()
                                .child(row.title.clone())
                                .into_any_element(),
                        })
                        .when(self.seen.is_unseen(row, self.selected.as_ref()), |this| {
                            // A word, not a dot: "new" is not said by
                            // colour alone (§6.4).
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(tokens.radius.mark))
                                    .bg(tokens.colors().accent.opacity(0.18))
                                    .text_xs()
                                    .text_color(tokens.colors().accent)
                                    .child(rust_i18n::t!("sidebar.unseen").to_string()),
                            )
                        })
                        .children(self.pull_request_mark(index, row, cx))
                        .when(!self.holds.here(&row.workspace), |this| {
                            this.child(
                                Icon::new(IconName::ExternalLink)
                                    .size_3()
                                    .text_color(tokens.colors().text_muted),
                            )
                        })
                        .when(row.pinned, |this| {
                            this.child(
                                Icon::new(IconName::StarFill)
                                    .size_3()
                                    .text_color(tokens.colors().text_muted),
                            )
                        })
                        .when(row.queued > 0, |this| {
                            // How much is waiting, in a word and a number,
                            // so a held queue is findable from the list.
                            this.child(
                                div()
                                    .px_1()
                                    .rounded(px(tokens.radius.mark))
                                    .bg(tokens.colors().row_active())
                                    .text_xs()
                                    .text_color(tokens.colors().text_secondary)
                                    .child(
                                        rust_i18n::t!("sidebar.queued", count = row.queued)
                                            .to_string(),
                                    ),
                            )
                        })
                        .when(row.status.conflict, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(tokens.colors().status_error)
                                    .child("!"),
                            )
                        })
                        .when(row.status.dirty && !row.status.conflict, |this| {
                            // An unlabelled ring: there is no room for the
                            // word, and "there are changes here" is the whole
                            // message. Hollow, so it is not the filled dot
                            // that means an agent is waiting.
                            this.child(
                                div()
                                    .size(px(7.))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(tokens.colors().text_muted),
                            )
                        })
                        .child(self.status(row, cx))
                        // Who is on it, in the vendor's own colour — the only
                        // colour a quiet row has. Under the pointer the same
                        // square is the row's menu.
                        .child(
                            div()
                                .id(("session-menu", index))
                                .relative()
                                .size(px(18.))
                                .flex_shrink_0()
                                .rounded(px(tokens.radius.mark))
                                .cursor_pointer()
                                .when(menu_open, |this| this.bg(tokens.colors().row_active()))
                                .hover(|this| this.bg(tokens.colors().row_active()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.snoozing = false;
                                    this.menu_at = None;
                                    this.menu_for = (this.menu_for.as_ref()
                                        != Some(&menu_workspace))
                                    .then(|| menu_workspace.clone());
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(2.))
                                        .left(px(2.))
                                        .when(menu_open, |this| this.opacity(0.))
                                        .group_hover(SESSION_ROW, |this| this.opacity(0.))
                                        .child(
                                            row.agent.logo().size(px(14.)).text_color(
                                                row.agent
                                                    .brand_color()
                                                    .unwrap_or(tokens.colors().text_secondary),
                                            ),
                                        ),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .top(px(2.))
                                        .left(px(2.))
                                        .when(!menu_open, |this| this.opacity(0.))
                                        .group_hover(SESSION_ROW, |this| this.opacity(1.))
                                        .child(
                                            Icon::new(IconName::Ellipsis)
                                                .size(px(14.))
                                                .text_color(tokens.colors().text_secondary),
                                        ),
                                )
                                .children(actions),
                        ),
                )
                .children(folder_controls)
                .children(row.snoozed_until.map(|until| {
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(
                            rust_i18n::t!(
                                "sidebar.snoozed_until",
                                until = ginka_ui::snooze::until_label(until, chrono::Local::now())
                            )
                            .to_string(),
                        )
                }))
                .map(|this| match note_field {
                    Some(field) => this.child(ginka_ui::field::input(&field)),
                    None => this.children(row.status_note.clone().map(|note| {
                        // What the agent says it is doing, in its own
                        // words; the title says what it was asked.
                        div()
                            .w_full()
                            .text_xs()
                            .italic()
                            .text_color(tokens.colors().text_muted)
                            .truncate()
                            .child(note)
                    })),
                })
                .children(stack_field.map(|field| ginka_ui::field::input(&field))),
        )
    }

    /// Start renaming a conversation, with its title in a focused field.
    fn start_rename(
        &mut self,
        workspace: WorkspaceId,
        session: SessionId,
        title: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.foldering = None;
        self.folder_picker = None;
        self.move_picker = None;
        self.folder_targets.clear();
        let field = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_value(title.to_string(), window, cx);
            state
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let title = field.read(cx).value().trim().to_string();
                if let Some((_, session, _)) = this.renaming.take() {
                    cx.emit(SidebarEvent::Rename { session, title });
                }
                cx.notify();
            }
            InputEvent::Blur => {
                this.renaming = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        self.menu_for = None;
        self.renaming = Some((workspace, session, field));
        cx.notify();
    }

    /// Where the selected project stands in the sidebar, for the palette.
    pub fn selected_project_place(&self) -> Option<ginka_ui::palette::ProjectPlace> {
        let selected = self.selected_project()?;
        let index = self
            .projects
            .iter()
            .position(|project| &project.name == selected)?;
        let now = chrono::Utc::now().timestamp();
        Some(ginka_ui::palette::ProjectPlace {
            index,
            count: self.projects.len(),
            muted: ginka_ui::notify::muted(&self.muted, &selected.0, now),
            git: self.has_worktrees(selected),
        })
    }

    /// Do one of the project menu's actions to the selected project: the
    /// palette's way into the menu, for a keyboard.
    pub fn act_on_selected_project(
        &mut self,
        action: ginka_ui::palette::ProjectAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ginka_ui::palette::ProjectAction;
        let Some(place) = self.selected_project_place() else {
            return;
        };
        let Some(project) = self.projects.get(place.index).cloned() else {
            return;
        };
        match action {
            ProjectAction::NewWorktree => self.start_branching(project.name, None, window, cx),
            ProjectAction::Rename => self.start_labelling(project.name, project.label, window, cx),
            ProjectAction::MoveUp if place.index > 0 => cx.emit(SidebarEvent::MoveProject {
                project: project.name,
                index: place.index as u32 - 1,
            }),
            ProjectAction::MoveDown if place.index + 1 < place.count => {
                cx.emit(SidebarEvent::MoveProject {
                    project: project.name,
                    index: place.index as u32 + 1,
                })
            }
            ProjectAction::MoveUp | ProjectAction::MoveDown => {}
            ProjectAction::Mute(choice) => cx.emit(SidebarEvent::MuteProject {
                project: project.name,
                until: Some(choice.until(chrono::Utc::now().timestamp())),
            }),
            ProjectAction::Unmute => cx.emit(SidebarEvent::MuteProject {
                project: project.name,
                until: None,
            }),
        }
    }

    /// Do one of the row menu's actions to the selected row: the palette's
    /// way into the menu, for a keyboard (`ginka_ui::palette::RowAction`).
    pub fn act_on_selected(
        &mut self,
        action: ginka_ui::palette::RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ginka_ui::palette::RowAction;
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        match action {
            RowAction::Rename => {
                if let Some(session) = row.session.clone() {
                    self.start_rename(
                        row.workspace.clone(),
                        session,
                        row.title.clone(),
                        window,
                        cx,
                    );
                }
            }
            RowAction::Move => self.start_move(&row, window, cx),
            RowAction::Folder => {
                self.start_folder_picker(row.workspace.clone(), row.folder.clone(), window, cx);
            }
            RowAction::StatusNote => {
                self.start_note(row.workspace.clone(), row.status_note.clone(), window, cx)
            }
            RowAction::TogglePin => cx.emit(SidebarEvent::Pin {
                workspace: row.workspace.clone(),
                pinned: !row.pinned,
            }),
            RowAction::Snooze(choice) => cx.emit(SidebarEvent::Snooze {
                workspace: row.workspace.clone(),
                until: Some(choice.until(chrono::Local::now())),
            }),
            RowAction::Wake => cx.emit(SidebarEvent::Snooze {
                workspace: row.workspace.clone(),
                until: None,
            }),
            RowAction::Archive => cx.emit(SidebarEvent::Archive {
                workspace: row.workspace.clone(),
                archived: true,
            }),
            RowAction::ResolveConflicts => cx.emit(SidebarEvent::ResolveConflicts {
                workspace: row.workspace.clone(),
            }),
        }
    }

    /// Start writing a workspace's status note, with the current one in a
    /// focused field. Enter saves; an empty field clears the note.
    fn start_note(
        &mut self,
        workspace: WorkspaceId,
        note: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.foldering = None;
        self.folder_picker = None;
        self.move_picker = None;
        self.folder_targets.clear();
        let field = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(rust_i18n::t!("sidebar.note.placeholder").to_string());
            if let Some(note) = &note {
                state.set_value(note.to_string(), window, cx);
            }
            state
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let text = field.read(cx).value().trim().to_string();
                if let Some((workspace, _)) = this.noting.take() {
                    cx.emit(SidebarEvent::SetStatusNote {
                        workspace,
                        note: (!text.is_empty()).then_some(text),
                    });
                }
                cx.notify();
            }
            InputEvent::Blur => {
                this.noting = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        self.menu_for = None;
        self.noting = Some((workspace, field));
        cx.notify();
    }

    /// Submit only the frozen, still-visible target set.
    fn submit_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        let targets = std::mem::take(&mut self.folder_targets);
        if !ginka_ui::folders::valid_targets(&targets, &self.batch_order()) {
            return;
        }
        if targets.len() == 1 {
            cx.emit(SidebarEvent::SetFolder {
                workspace: targets[0].clone(),
                folder,
            });
        } else if let Some((project, _)) = targets[0].parts() {
            cx.emit(SidebarEvent::SetFolders {
                project,
                workspaces: targets,
                folder,
            });
        }
        self.batch = Selection::default();
        self.selecting = false;
    }

    /// Turns selecting several rows on and off, beside the filter: it is a mode
    /// of the whole list, not a row of it.
    fn selection_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        Button::new("select-workspaces")
            .ghost()
            .small()
            .icon(Icon::empty().path(ginka_ui::assets::icon::LIST_CHECK))
            .selected(self.selecting)
            .tooltip(
                rust_i18n::t!(if self.selecting {
                    "sidebar.selection.done"
                } else {
                    "sidebar.selection.start"
                })
                .to_string(),
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.selecting = !this.selecting;
                this.batch = Selection::default();
                if let Some(workspace) = &this.selected {
                    this.batch.anchor(workspace);
                }
                this.folder_picker = None;
                this.move_picker = None;
                this.foldering = None;
                this.folder_targets.clear();
                cx.notify();
            }))
    }

    fn batch_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let targets = self.batch.targets(&self.batch_order());
        let count = targets.len();
        h_flex()
            .px_3()
            .pb_1()
            .gap_1()
            .flex_wrap()
            .when(self.selecting, |this| {
                this.child(
                    div()
                        .text_xs()
                        .child(rust_i18n::t!("sidebar.selection.count", count = count).to_string()),
                )
                .children([true, false].into_iter().map(|pinned| {
                    let targets = targets.clone();
                    Button::new(if pinned {
                        "pin-workspaces"
                    } else {
                        "unpin-workspaces"
                    })
                    .ghost()
                    .small()
                    .label(
                        rust_i18n::t!(if pinned {
                            "sidebar.action.pin"
                        } else {
                            "sidebar.action.unpin"
                        })
                        .to_string(),
                    )
                    .disabled(!ginka_ui::folders::valid_targets(
                        &targets,
                        &self.batch_order(),
                    ))
                    .tooltip(
                        rust_i18n::t!(if pinned {
                            "sidebar.selection.pin"
                        } else {
                            "sidebar.selection.unpin"
                        })
                        .to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Recheck the visible selection when activating a rendered control.
                        if !ginka_ui::folders::valid_targets(&targets, &this.batch_order()) {
                            return;
                        }
                        if let Some((project, _)) = targets.first().and_then(WorkspaceId::parts) {
                            cx.emit(SidebarEvent::PinMany {
                                project,
                                workspaces: targets.clone(),
                                pinned,
                            });
                            this.batch = Selection::default();
                            this.selecting = false;
                            this.folder_picker = None;
                            this.move_picker = None;
                            this.foldering = None;
                            this.folder_targets.clear();
                            cx.notify();
                        }
                    }))
                }))
                .children([true, false].into_iter().map(|archived| {
                    let targets = targets.clone();
                    Button::new(if archived {
                        "archive-workspaces"
                    } else {
                        "restore-workspaces"
                    })
                    .ghost()
                    .small()
                    .label(
                        rust_i18n::t!(if archived {
                            "sidebar.action.archive"
                        } else {
                            "sidebar.action.restore"
                        })
                        .to_string(),
                    )
                    .disabled(!ginka_ui::folders::valid_targets(
                        &targets,
                        &self.batch_order(),
                    ))
                    .tooltip(
                        rust_i18n::t!(if archived {
                            "sidebar.selection.archive"
                        } else {
                            "sidebar.selection.restore"
                        })
                        .to_string(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Recheck the visible selection when activating a rendered control.
                        if !ginka_ui::folders::valid_targets(&targets, &this.batch_order()) {
                            return;
                        }
                        if let Some((project, _)) = targets.first().and_then(WorkspaceId::parts) {
                            cx.emit(SidebarEvent::ArchiveMany {
                                project,
                                workspaces: targets.clone(),
                                archived,
                            });
                            this.batch = Selection::default();
                            this.selecting = false;
                            this.folder_picker = None;
                            this.move_picker = None;
                            this.foldering = None;
                            this.folder_targets.clear();
                            cx.notify();
                        }
                    }))
                }))
                .child(
                    Button::new("move-workspaces")
                        .ghost()
                        .small()
                        .label(rust_i18n::t!("sidebar.action.folder").to_string())
                        .disabled(!ginka_ui::folders::valid_targets(
                            &targets,
                            &self.batch_order(),
                        ))
                        .tooltip(rust_i18n::t!("sidebar.selection.limit").to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(first) = targets.first() {
                                this.start_folder_picker(first.clone(), None, window, cx);
                                this.folder_targets = targets.clone();
                            }
                        })),
                )
            })
    }

    /// Ask where the conversation in `row` is to go on.
    fn start_move(&mut self, row: &SessionRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = row.session.clone() else {
            return;
        };
        let options: Vec<MoveOption> =
            ginka_ui::moving::destinations(&row.workspace, &self.projects, &self.rows)
                .into_iter()
                .map(|(place, label)| MoveOption {
                    title: match &place {
                        MoveTo::New(_) => {
                            rust_i18n::t!("sidebar.move.new", project = label).to_string()
                        }
                        MoveTo::Workspace(_) => label,
                    }
                    .into(),
                    place,
                })
                .collect();
        let picker = cx.new(|cx| {
            SelectState::new(SearchableVec::new(options), None, window, cx).searchable(true)
        });
        self.foldering = None;
        self.folder_picker = None;
        self.folder_targets.clear();
        self.noting = None;
        self.renaming = None;
        self.menu_for = None;
        let title = row.title.clone();
        cx.subscribe(
            &picker,
            move |this, source, event: &SelectEvent<SearchableVec<MoveOption>>, cx| {
                let SelectEvent::Confirm(Some(to)) = event else {
                    return;
                };
                let Some((session, from, _)) = this
                    .move_picker
                    .take_if(|(_, _, picker)| picker.entity_id() == source.entity_id())
                else {
                    return;
                };
                let branch = match to {
                    MoveTo::New(project) => {
                        ginka_ui::moving::branch(&title, &from, project, &this.rows)
                    }
                    MoveTo::Workspace(_) => String::new(),
                };
                cx.emit(SidebarEvent::MoveSession {
                    session,
                    from,
                    to: to.clone(),
                    branch,
                });
                cx.notify();
            },
        )
        .detach();
        self.move_picker = Some((session, row.workspace.clone(), picker.clone()));
        picker.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Choose a destination from every registered workspace in the same project.
    fn start_folder_picker(
        &mut self,
        workspace: WorkspaceId,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((project, _)) = workspace.parts() else {
            return;
        };
        self.move_picker = None;
        self.folder_targets = vec![workspace.clone()];
        let options: Vec<FolderOption> = ginka_ui::folders::destinations(
            &project,
            self.rows
                .iter()
                .map(|row| (&row.workspace, row.folder.as_deref())),
        )
        .into_iter()
        .map(|destination| {
            let title = match &destination {
                Destination::Ungrouped => rust_i18n::t!("sidebar.folder.ungrouped").to_string(),
                Destination::New => rust_i18n::t!("sidebar.folder.new").to_string(),
                Destination::Existing(name) => name.clone(),
            }
            .into();
            FolderOption { title, destination }
        })
        .collect();
        let selected = folder
            .map(Destination::Existing)
            .unwrap_or(Destination::Ungrouped);
        let picker = cx.new(|cx| {
            let mut state =
                SelectState::new(SearchableVec::new(options), None, window, cx).searchable(true);
            state.set_selected_value(&selected, window, cx);
            state
        });
        self.foldering = None;
        self.noting = None;
        self.renaming = None;
        self.menu_for = None;
        cx.subscribe_in(
            &picker,
            window,
            |this, source, event: &SelectEvent<SearchableVec<FolderOption>>, window, cx| {
                let SelectEvent::Confirm(Some(destination)) = event else {
                    return;
                };
                if this
                    .folder_picker
                    .as_ref()
                    .is_none_or(|(_, picker)| picker.entity_id() != source.entity_id())
                {
                    return;
                }
                if let Some((workspace, _)) = this.folder_picker.take() {
                    match destination {
                        Destination::New => this.start_folder(workspace, None, window, cx),
                        Destination::Ungrouped => this.submit_folder(None, cx),
                        Destination::Existing(name) => this.submit_folder(Some(name.clone()), cx),
                    }
                }
                cx.notify();
            },
        )
        .detach();
        self.folder_picker = Some((workspace, picker.clone()));
        picker.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Name the frozen selection's folder. Enter saves; an empty name ungroups.
    fn start_folder(
        &mut self,
        workspace: WorkspaceId,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.folder_picker = None;
        self.move_picker = None;
        let field = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder(rust_i18n::t!("sidebar.folder.placeholder").to_string());
            if let Some(folder) = &folder {
                state.set_value(folder.clone(), window, cx);
            }
            state
        });
        self.noting = None;
        self.renaming = None;
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this, field, event: &InputEvent, cx| {
            if this
                .foldering
                .as_ref()
                .is_none_or(|(_, current)| current.entity_id() != field.entity_id())
            {
                return;
            }
            match event {
                InputEvent::PressEnter { .. } => {
                    let text = field.read(cx).value().trim().to_string();
                    this.foldering = None;
                    this.submit_folder((!text.is_empty()).then_some(text), cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.foldering = None;
                    this.folder_targets.clear();
                    cx.notify();
                }
                _ => {}
            }
        })
        .detach();
        self.menu_for = None;
        self.foldering = Some((workspace, field));
        cx.notify();
    }

    /// The row's actions, under it while its menu is open.
    fn row_actions(&self, row: &SessionRow, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::sidebar(cx).clone();
        let key = row.workspace.0.clone();
        // `None` while the menu is its usual self; the times to choose from
        // once Snooze was pressed.
        if self.snoozing {
            let choices = ginka_ui::snooze::SnoozeFor::CHOICES.map(|choice| {
                let workspace = row.workspace.clone();
                menu_item(
                    &tokens,
                    format!("snooze:{choice:?}:{key}"),
                    Icon::new(IconName::Moon),
                    choice.label(),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.close_row_menu();
                    cx.emit(SidebarEvent::Snooze {
                        workspace: workspace.clone(),
                        until: Some(choice.until(chrono::Local::now())),
                    });
                    cx.notify();
                }))
            });
            return floating_menu(
                &tokens,
                self.menu_at,
                vec![choices.into_iter().collect()],
                cx.listener(|this, _, _, cx| {
                    this.close_row_menu();
                    cx.notify();
                }),
            )
            .into_any_element();
        }
        let snooze = {
            let workspace = row.workspace.clone();
            let snoozed = row.snoozed_until.is_some();
            menu_item(
                &tokens,
                format!("snooze:{key}"),
                Icon::new(IconName::Moon),
                rust_i18n::t!(if snoozed {
                    "sidebar.action.wake"
                } else {
                    "sidebar.action.snooze"
                })
                .to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if snoozed {
                    this.close_row_menu();
                    cx.emit(SidebarEvent::Snooze {
                        workspace: workspace.clone(),
                        until: None,
                    });
                } else {
                    this.snoozing = true;
                }
                cx.notify();
            }))
        };
        let (pin_ws, archive_ws) = (row.workspace.clone(), row.workspace.clone());
        let pinned = row.pinned;
        let rename = row.session.clone().map(|session| {
            let workspace = row.workspace.clone();
            let title = row.title.clone();
            menu_item(
                &tokens,
                format!("rename:{key}"),
                Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN),
                rust_i18n::t!("sidebar.action.rename").to_string(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.menu_for = None;
                this.start_rename(
                    workspace.clone(),
                    session.clone(),
                    title.clone(),
                    window,
                    cx,
                );
            }))
        });
        // The same note an agent writes over MCP: the reader's own word on
        // where this workspace stands.
        let note = {
            let workspace = row.workspace.clone();
            let current = row.status_note.clone();
            menu_item(
                &tokens,
                format!("note:{key}"),
                Icon::empty().path(ginka_ui::assets::icon::NOTEBOOK),
                rust_i18n::t!("sidebar.action.note").to_string(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.start_note(workspace.clone(), current.clone(), window, cx);
            }))
        };
        let folder = {
            let workspace = row.workspace.clone();
            let current = row.folder.clone();
            menu_item(
                &tokens,
                format!("folder:{key}"),
                Icon::new(IconName::Folder),
                rust_i18n::t!("sidebar.action.folder").to_string(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.start_folder_picker(workspace.clone(), current.clone(), window, cx);
            }))
        };
        let on_top = row
            .workspace
            .parts()
            .map(|(project, _)| project)
            .filter(|project| self.has_worktrees(project) && row.branch != "HEAD")
            .map(|project| {
                let workspace = row.workspace.clone();
                menu_item(
                    &tokens,
                    format!("stack:{key}"),
                    Icon::empty().path(ginka_ui::assets::icon::GIT_BRANCH),
                    rust_i18n::t!("sidebar.action.stack").to_string(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_row_menu();
                    this.start_branching(project.clone(), Some(workspace.clone()), window, cx);
                }))
            });
        let relocate = ginka_ui::moving::can_move(row).then(|| {
            let row = row.clone();
            menu_item(
                &tokens,
                format!("move:{key}"),
                Icon::new(IconName::ArrowRight),
                rust_i18n::t!("sidebar.action.move").to_string(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.start_move(&row, window, cx);
            }))
        });
        // The id `ginka session …` and MCP take, for a reader driving this
        // conversation from a terminal or another agent.
        let copy_id = row.session.clone().map(|session| {
            menu_item(
                &tokens,
                format!("copy-id:{key}"),
                Icon::new(IconName::Copy),
                rust_i18n::t!("sidebar.action.copy_id").to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.menu_for = None;
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(session.0.clone()));
                cx.notify();
            }))
        });
        let pop_out = self.holds.here(&row.workspace).then(|| {
            let workspace = row.workspace.clone();
            menu_item(
                &tokens,
                format!("pop-out:{key}"),
                Icon::new(IconName::ExternalLink),
                rust_i18n::t!("sidebar.action.pop_out").to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.menu_for = None;
                cx.emit(SidebarEvent::PopOut(workspace.clone()));
                cx.notify();
            }))
        });
        let copy_link = row.session.clone().map(|session| {
            menu_item(
                &tokens,
                format!("copy-link:{key}"),
                Icon::new(IconName::ExternalLink),
                rust_i18n::t!("sidebar.action.copy_link").to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.menu_for = None;
                let link = format!("{}session/{}", ginka_core::links::SCHEME, session.0);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(link));
                cx.notify();
            }))
        });
        let pin = menu_item(
            &tokens,
            format!("pin:{key}"),
            Icon::new(if pinned {
                IconName::StarOff
            } else {
                IconName::Star
            }),
            if pinned {
                rust_i18n::t!("sidebar.action.unpin").to_string()
            } else {
                rust_i18n::t!("sidebar.action.pin").to_string()
            },
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.menu_for = None;
            cx.emit(SidebarEvent::Pin {
                workspace: pin_ws.clone(),
                pinned: !pinned,
            });
            cx.notify();
        }));
        let archive = menu_item(
            &tokens,
            format!("archive:{key}"),
            Icon::new(IconName::Inbox),
            rust_i18n::t!("sidebar.action.archive").to_string(),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.menu_for = None;
            cx.emit(SidebarEvent::Archive {
                workspace: archive_ws.clone(),
                archived: true,
            });
            cx.notify();
        }));
        // Offered only on a row whose worktree is stopped on conflicts:
        // that is the one state where "have the agent sort it out" is a
        // single, well-defined request.
        let resolve = row.status.conflict.then(|| {
            let workspace = row.workspace.clone();
            menu_item(
                &tokens,
                format!("resolve:{key}"),
                Icon::empty().path(ginka_ui::assets::icon::GIT_MERGE),
                rust_i18n::t!("sidebar.action.resolve").to_string(),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.menu_for = None;
                this.select_workspace(&workspace, cx);
                cx.emit(SidebarEvent::ResolveConflicts {
                    workspace: workspace.clone(),
                });
                cx.notify();
            }))
        });
        // Forgetting is for good — the transcript and its checkpoints go,
        // and a running turn is stopped — so it asks twice.
        let forget = row.session.clone().map(|session| {
            let armed = self.removing == Some(Removal::Session(session.clone()));
            losing_item(
                &tokens,
                format!("forget:{key}"),
                if armed {
                    rust_i18n::t!("sidebar.action.forget.confirm").to_string()
                } else {
                    rust_i18n::t!("sidebar.action.forget").to_string()
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                if armed {
                    this.removing = None;
                    this.menu_for = None;
                    cx.emit(SidebarEvent::RemoveSession {
                        session: session.clone(),
                    });
                } else {
                    this.removing = Some(Removal::Session(session.clone()));
                }
                cx.notify();
            }))
        });
        floating_menu(
            &tokens,
            self.menu_at,
            vec![
                resolve.into_iter().collect(),
                rename.into_iter().chain([note, folder, pin]).collect(),
                on_top.into_iter().chain(relocate).chain(pop_out).collect(),
                copy_id.into_iter().chain(copy_link).collect(),
                vec![snooze, archive],
                forget.into_iter().collect(),
            ],
            cx.listener(|this, _, _, cx| {
                this.close_row_menu();
                cx.notify();
            }),
        )
        .into_any_element()
    }

    /// Close the open row menu and forget what it was in the middle of.
    fn close_row_menu(&mut self) {
        self.menu_for = None;
        self.removing = None;
        self.snoozing = false;
    }

    /// One item of the session list (`ginka_ui::session_list::Entry`).
    fn session_entry(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        use ginka_ui::session_list::Entry;
        let Some(entry) = self.entries.get(index).cloned() else {
            return div().into_any_element();
        };
        let item = div()
            .w_full()
            .pb_0p5()
            .when(matches!(&entry, Entry::Project(..)), |row| row.pt_2());
        match entry {
            Entry::Empty => {
                let tokens = Tokens::sidebar(cx);
                item.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(rust_i18n::t!("sidebar.sessions.empty").to_string()),
                )
                .into_any_element()
            }
            Entry::Project(name, sessions) => {
                let position = self
                    .projects
                    .iter()
                    .position(|project| project.name == name)
                    .unwrap_or_default();
                let label = self
                    .projects
                    .get(position)
                    .map(|project| project.label.clone())
                    .unwrap_or_else(|| name.0.clone().into());
                let count = self.projects.len();
                item.child(self.project_header(name, label, position, count, sessions, cx))
                    .into_any_element()
            }
            Entry::Folder(project, name) => {
                let collapsed = self.collapsed_folders.is_collapsed(&project, &name);
                let searching = !self.search_query.trim().is_empty();
                let tokens = Tokens::sidebar(cx);
                item.child(
                    Button::new(SharedString::from(format!("folder:{}:{}", project.0, name)))
                        .ghost()
                        .small()
                        .w_full()
                        .justify_start()
                        .text_color(tokens.colors().text_muted)
                        .icon(if collapsed && !searching {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .label(name.clone())
                        .tooltip(
                            rust_i18n::t!(
                                if searching {
                                    "sidebar.folder.search_open"
                                } else if collapsed {
                                    "sidebar.folder.expand"
                                } else {
                                    "sidebar.folder.collapse"
                                },
                                name = name.clone()
                            )
                            .to_string(),
                        )
                        .disabled(searching)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.collapsed_folders
                                .set_collapsed(&project, &name, !collapsed);
                            cx.emit(SidebarEvent::FolderVisibility {
                                project: project.clone(),
                                folder: name.clone(),
                                collapsed: !collapsed,
                            });
                            cx.notify();
                        })),
                )
                .into_any_element()
            }
            Entry::Row(row) => match self.rows.get(row).cloned() {
                Some(session) => {
                    let moving = self.moving.get(&session.workspace).copied();
                    let item = item.child(self.session_row(row, &session, cx));
                    match moving {
                        // Slides in from a row's height away, the way it
                        // came, and fades up as it settles.
                        Some((direction, _, number)) => {
                            let from = match direction {
                                ginka_ui::motion::Moved::Up => 28.,
                                ginka_ui::motion::Moved::Down => -28.,
                            };
                            let key = format!("reorder:{}:{number}", session.workspace.0);
                            item.relative()
                                .with_animation(
                                    SharedString::from(key),
                                    Animation::new(ginka_ui::motion::REORDER)
                                        .with_easing(ginka_ui::motion::ease_out),
                                    move |item, delta| {
                                        item.top(px(from * (1. - delta))).opacity(0.4 + 0.6 * delta)
                                    },
                                )
                                .into_any_element()
                        }
                        None => item.into_any_element(),
                    }
                }
                None => item.into_any_element(),
            },
            Entry::SnoozedHeading(count) => item
                .pt_2()
                .child(
                    self.section_header(
                        ("snoozed-header", index).into(),
                        rust_i18n::t!("sidebar.snoozed", count = count).to_string(),
                        self.snoozed_open,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.snoozed_open = !this.snoozed_open;
                        cx.notify();
                    })),
                )
                .into_any_element(),
            Entry::Snoozed(row) => match self.rows.get(row).cloned() {
                Some(session) => item
                    .child(self.session_row(row, &session, cx))
                    .into_any_element(),
                None => item.into_any_element(),
            },
            Entry::ArchivedHeading => item
                .pt_2()
                .child(
                    self.section_header(
                        "archived-header".into(),
                        rust_i18n::t!("sidebar.archived").to_string(),
                        self.archived_open,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.archived_open = !this.archived_open;
                        cx.notify();
                    })),
                )
                .into_any_element(),
            Entry::Archived(row) => match self.rows.get(row).cloned() {
                Some(session) => item
                    .child(self.archived_row(row, &session, cx))
                    .into_any_element(),
                None => item.into_any_element(),
            },
        }
    }

    /// A section's heading, with the chevron that says whether it is open.
    fn section_header(&self, id: ElementId, label: String, open: bool, cx: &App) -> Stateful<Div> {
        let tokens = Tokens::sidebar(cx);
        h_flex()
            .id(id)
            .w_full()
            .px_2p5()
            .py_1p5()
            .justify_between()
            .items_center()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(label),
            )
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size_3()
                .text_color(tokens.colors().text_muted),
            )
    }

    /// Share folder destination controls across active and archived rows.
    fn folder_controls(&self, row: &SessionRow, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let folder_field = self
            .foldering
            .as_ref()
            .filter(|(workspace, _)| workspace == &row.workspace)
            .map(|(_, field)| field.clone());
        let folder_picker = self
            .folder_picker
            .as_ref()
            .filter(|(workspace, _)| workspace == &row.workspace)
            .map(|(_, picker)| picker.clone());
        let move_picker = self
            .move_picker
            .as_ref()
            .filter(|(_, workspace, _)| workspace == &row.workspace)
            .map(|(_, _, picker)| picker.clone());
        let mut controls = Vec::new();
        if let Some(picker) = move_picker {
            controls.push(
                div()
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.move_picker = None;
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(
                        Select::new(&picker)
                            .placeholder(rust_i18n::t!("sidebar.move.placeholder").to_string())
                            .accessibility_label(rust_i18n::t!("sidebar.action.move").to_string()),
                    )
                    .into_any_element(),
            );
        }
        if let Some(picker) = folder_picker {
            controls.push(
                (div()
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.folder_picker = None;
                            this.move_picker = None;
                            this.folder_targets.clear();
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(
                        Select::new(&picker).accessibility_label(
                            rust_i18n::t!("sidebar.action.folder").to_string(),
                        ),
                    ))
                .into_any_element(),
            );
        }
        if let Some(field) = folder_field {
            controls.push(
                (div()
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.foldering = None;
                            this.folder_targets.clear();
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(ginka_ui::field::input(&field)))
                .into_any_element(),
            );
        }
        controls
    }

    fn archived_row(
        &self,
        index: usize,
        row: &SessionRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let folder_controls = self.folder_controls(row, cx);
        let tokens = Tokens::sidebar(cx);
        let workspace = row.workspace.clone();
        let check_workspace = row.workspace.clone();
        let checked = self.batch.contains(&row.workspace);
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(("archived", index))
                    .group(SESSION_ROW)
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .when(checked, |this| this.bg(tokens.colors().row_active()))
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.modifiers().shift && this.in_batch_project(&workspace) {
                            this.batch.range(&workspace, &this.batch_order());
                            this.selecting = true;
                            cx.notify();
                        } else if this.selecting && this.in_batch_project(&workspace) {
                            this.batch.toggle(&workspace);
                            cx.notify();
                        }
                    }))
                    .when(
                        self.selecting && self.in_batch_project(&row.workspace),
                        |this| {
                            this.child(
                                Button::new(("workspace-check", index))
                                    .ghost()
                                    .small()
                                    .selected(checked)
                                    .label(if checked { "✓" } else { "□" })
                                    .accessibility_label(
                                        rust_i18n::t!(
                                            if checked {
                                                "sidebar.selection.uncheck"
                                            } else {
                                                "sidebar.selection.check"
                                            },
                                            name = row.title.to_string()
                                        )
                                        .to_string(),
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.batch.toggle(&check_workspace);
                                        cx.notify();
                                    })),
                            )
                        },
                    )
                    .child(
                        Icon::new(IconName::Inbox)
                            .size_3p5()
                            .text_color(tokens.colors().text_muted),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(NAME_SIZE))
                                    .text_color(tokens.colors().text_secondary)
                                    .truncate()
                                    .child(row.title.clone()),
                            )
                            .when(row.cleaned, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .truncate()
                                        .child(rust_i18n::t!("sidebar.folder_removed").to_string()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(row.age.clone()),
                    )
                    .child({
                        let workspace = row.workspace.clone();
                        div()
                            .id(("restore", index))
                            .opacity(0.)
                            .group_hover(SESSION_ROW, |this| this.opacity(1.))
                            .px_2()
                            .py_0p5()
                            .rounded(px(tokens.radius.mark))
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_active()))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(SidebarEvent::Archive {
                                    workspace: workspace.clone(),
                                    archived: false,
                                });
                            }))
                            .child(rust_i18n::t!("sidebar.action.restore").to_string())
                    })
                    .child({
                        // Deleting the worktree is for good, so it asks twice; the
                        // daemon refuses one with uncommitted work either way.
                        let workspace = row.workspace.clone();
                        let armed = self.removing == Some(Removal::Workspace(workspace.clone()));
                        div()
                            .id(("delete", index))
                            .when(!armed, |this| {
                                this.opacity(0.)
                                    .group_hover(SESSION_ROW, |this| this.opacity(1.))
                            })
                            .px_2()
                            .py_0p5()
                            .rounded(px(tokens.radius.mark))
                            .text_xs()
                            .text_color(if armed {
                                tokens.colors().status_error
                            } else {
                                tokens.colors().text_muted
                            })
                            .cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_active()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                if armed {
                                    this.removing = None;
                                    cx.emit(SidebarEvent::RemoveWorkspace {
                                        workspace: workspace.clone(),
                                    });
                                } else {
                                    this.removing = Some(Removal::Workspace(workspace.clone()));
                                }
                                cx.notify();
                            }))
                            .child(if armed {
                                rust_i18n::t!("sidebar.action.delete.confirm").to_string()
                            } else {
                                rust_i18n::t!("sidebar.action.delete").to_string()
                            })
                    }),
            )
            .children(folder_controls)
    }

    /// First run: nothing is registered yet.
    ///
    /// A quiet line under the section heading. The adjacent plus is the one
    /// way into the modal, so this state does not repeat it as another button.
    fn no_projects(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::sidebar(cx);
        div()
            .w_full()
            .px_3()
            .py_1p5()
            .text_xs()
            .text_color(tokens.colors().text_muted)
            .child(rust_i18n::t!("sidebar.empty.title").to_string())
    }

    /// Keep global controls in the same place regardless of the active agent.
    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::sidebar(cx).clone();
        let light = tokens.colors().light();
        h_flex()
            .w_full()
            .flex_shrink_0()
            .p_1p5()
            .gap_1()
            .items_center()
            .border_t_1()
            .border_color(tokens.colors().border_subtle)
            .child(div().flex_1().min_w_0().child(self.place_row(
                Place::Settings,
                Icon::new(IconName::Settings),
                rust_i18n::t!("nav.settings").to_string(),
                cx,
            )))
            .child(
                Button::new("appearance-toggle")
                    .ghost()
                    .small()
                    .icon(if light { IconName::Moon } else { IconName::Sun })
                    .tooltip(rust_i18n::t!("palette.appearance.toggle").to_string())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::ToggleAppearance))),
            )
    }
}

impl Render for SessionSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::sidebar(cx).clone();
        let entries = self.listing().entries();
        if let Some(from) = ginka_ui::session_list::first_difference(&self.entries, &entries) {
            let old = self.entries.len();
            self.session_list.splice(from..old, entries.len() - from);
        }
        // Which rows jumped since the last frame. Not on the first: a list
        // appearing is not a list reordering.
        let order: Vec<WorkspaceId> = ginka_ui::session_list::row_indices(&entries)
            .into_iter()
            .filter_map(|index| self.rows.get(index).map(|row| row.workspace.clone()))
            .collect();
        let batch_order = self
            .selected_project
            .as_ref()
            .map(|project| ginka_ui::folders::within(project, &order))
            .unwrap_or_default();
        self.batch.retain(&batch_order);
        if !self.folder_targets.is_empty()
            && !ginka_ui::folders::valid_targets(&self.folder_targets, &batch_order)
        {
            self.folder_picker = None;
            self.move_picker = None;
            self.foldering = None;
            self.folder_targets.clear();
        }
        if order != self.row_order {
            if !self.row_order.is_empty() {
                let now = std::time::Instant::now();
                for (workspace, direction) in ginka_ui::motion::moved(&self.batch_order(), &order) {
                    self.moves += 1;
                    self.moving.insert(workspace, (direction, now, self.moves));
                }
            }
            self.row_order = order;
        }
        self.moving
            .retain(|_, (_, started, _)| started.elapsed() < ginka_ui::motion::REORDER);
        self.entries = entries;

        let no_projects = self.projects.is_empty();
        let no_match = self.entries.is_empty() && !no_projects;
        let places = [
            (
                Place::Board,
                Icon::empty().path(ginka_ui::assets::icon::BOARD),
                rust_i18n::t!("nav.board").to_string(),
            ),
            (
                Place::Inbox,
                Icon::new(IconName::Inbox),
                rust_i18n::t!("nav.inbox").to_string(),
            ),
            (
                Place::Notes,
                Icon::empty().path(ginka_ui::assets::icon::NOTEBOOK),
                rust_i18n::t!("nav.notes").to_string(),
            ),
        ]
        .map(|(place, icon, label)| self.place_row(place, icon, label, cx).into_any_element());

        v_flex()
            .size_full()
            // Kept free for the window's own controls, which the shell lays
            // over this strip.
            .pt(ginka_ui::layout::HEADER_HEIGHT)
            .bg(tokens.colors().sidebar_glass())
            .border_r_1()
            .border_color(tokens.colors().border_subtle)
            .children(self.host_row(cx))
            .child(self.search_row(window, cx))
            .child(v_flex().px_2().pt_1().gap_0p5().children(places))
            .child(div().px_2().child(self.projects_section(cx)))
            .when(self.selecting, |this| this.child(self.batch_actions(cx)))
            .when(no_projects, |this| this.child(self.no_projects(cx)))
            .when(no_match, |this| {
                this.child(
                    div()
                        .px_4()
                        .py_2()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(rust_i18n::t!("sidebar.sessions.no_match").to_string()),
                )
            })
            .child(
                div().id("session-list").flex_1().min_h_0().px_2().child(
                    list(
                        self.session_list.clone(),
                        cx.processor(|this, index: usize, _window, cx| {
                            this.session_entry(index, cx)
                        }),
                    )
                    .size_full(),
                ),
            )
            .child(self.footer(cx))
    }
}

/// A menu of a row's actions, floating under the button that opened it.
///
/// It opens at the pointer where a right click asked for it (`at`), and under
/// its `…` otherwise. `groups` are set apart by a hairline, an empty one leaving none.
///
/// Drawn over the list rather than into it: a menu that pushed the rows
/// below it down would move the row the pointer was about to click.
fn floating_menu(
    tokens: &Tokens,
    at: Option<Point<Pixels>>,
    groups: Vec<Vec<Stateful<Div>>>,
    dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Deferred {
    deferred(
        anchored()
            .map(|this| match at {
                Some(at) => this.anchor(Anchor::TopLeft).position(at),
                None => this.anchor(Anchor::TopRight),
            })
            .snap_to_window_with_margin(px(8.))
            .child(ginka_ui::motion::rise_in(
                "row-menu",
                v_flex()
                    .mt_1()
                    .min_w(px(168.))
                    .p_1()
                    .gap_0p5()
                    .rounded(px(tokens.radius.surface))
                    .bg(tokens.colors().popover())
                    .border_1()
                    .border_color(tokens.colors().border_strong)
                    .shadow(tokens.colors().float_shadow())
                    .on_mouse_down_out(dismiss)
                    .children(
                        groups
                            .into_iter()
                            .filter(|group| !group.is_empty())
                            .enumerate()
                            .map(|(at, group)| {
                                v_flex()
                                    .w_full()
                                    .gap_0p5()
                                    .when(at > 0, |this| {
                                        this.mt_1()
                                            .pt_1()
                                            .border_t_1()
                                            .border_color(tokens.colors().border_subtle)
                                    })
                                    .children(group)
                            }),
                    ),
            )),
    )
    .with_priority(1)
}

/// One action of a [`floating_menu`].
fn menu_item(tokens: &Tokens, id: String, icon: Icon, label: String) -> Stateful<Div> {
    let colors = tokens.colors();
    item_toned(
        tokens,
        id,
        icon,
        label,
        colors.text_primary,
        colors.text_muted,
    )
}

/// A [`menu_item`] in the colours given for its words and its mark.
fn item_toned(
    tokens: &Tokens,
    id: String,
    icon: Icon,
    label: String,
    words: Hsla,
    mark: Hsla,
) -> Stateful<Div> {
    h_flex()
        .id(SharedString::from(id))
        .w_full()
        .px_2()
        .py_1p5()
        .gap_2()
        .items_center()
        .rounded(px(tokens.radius.mark))
        .text_sm()
        .text_color(words)
        .cursor_pointer()
        .hover(|this| this.bg(tokens.colors().row_hover()))
        .child(icon.size_3p5().text_color(mark))
        .child(label)
}

/// The [`menu_item`] that loses something: in the colour of a failure, and the
/// last of its menu, in a group of its own.
fn losing_item(tokens: &Tokens, id: String, label: String) -> Stateful<Div> {
    let color = tokens.colors().status_error;
    item_toned(
        tokens,
        id,
        Icon::empty().path(ginka_ui::assets::icon::TRASH),
        label,
        color,
        color,
    )
}
