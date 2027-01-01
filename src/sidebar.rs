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
//! The headings are themselves selectable, because a project is something the
//! reader picks *before* there is a conversation: choosing one and then "new
//! chat" is how a chat is started in it, and a heading that could only be read
//! would leave that flow with no way in.

use ginka_protocol::{ProjectName, PullRequestState, SessionId, WorkspaceId};
use ginka_ui::Tokens;
use ginka_ui::folders::{Destination, Selection};
use ginka_ui::workspace::{AgentState, ProjectRow, SessionRow, tree};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, h_flex,
    scroll::ScrollableElement as _, v_flex,
};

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

/// Emitted when the user picks a row.
///
/// No payload: the shell reads the selection back through `selected_row`, so
/// there is one place that decides what "selected" means. The sidebar does not
/// know what the centre column does with it, and the shell does not know how
/// the sidebar is drawn.
pub enum SidebarEvent {
    Selected,
    /// Switch between the dark and the light theme.
    ToggleAppearance,
    /// A project was picked, and no workspace under it. The centre column has
    /// no conversation to show for that, which is exactly the point: it shows
    /// the home screen, aimed at this project.
    ProjectSelected,
    /// The reader asked for a project to be registered. The sidebar does not
    /// know how to pick a folder or how to reach the daemon; the shell does.
    AddProjectRequested,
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
    /// Put a project at another place in the rail.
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

/// Where the window is, as the project rail offers it (`docs/ui.md` §3.2).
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
    rows: Vec<SessionRow>,
    /// The workspace the centre column is showing, if it is showing one.
    ///
    /// By id rather than by index: rows are sorted by attention, so an index
    /// means nothing across a reload and keeping one would move the user's
    /// selection whenever an agent started somewhere else. By workspace rather
    /// than by branch, because the branch is the live one — an agent that
    /// checks out something else inside the worktree must not move the
    /// selection out from under the reader mid-answer.
    selected: Option<WorkspaceId>,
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
    collapsed_folders: ginka_core::settings::CollapsedWorkspaceFolders,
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
    /// The login the next prompt runs on, and its headroom, for the footer
    /// (`docs/accounts.md` §11). The shell decides both; the sidebar draws
    /// them.
    account: Option<(String, Option<String>)>,
    /// The session-list search field, owned by the shell so its events can
    /// update this view without putting decision logic in the binary crate.
    search: Entity<InputState>,
    search_query: String,
    /// Whether a locally picked project path names the daemon's filesystem.
    local_paths: bool,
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
    /// The project whose menu is open in the rail.
    project_menu_for: Option<ProjectName>,
    /// The project being renamed, and the field its name is typed in.
    labelling: Option<(ProjectName, Entity<InputState>)>,
    /// The conversation being renamed, and the field its title is typed in.
    renaming: Option<(WorkspaceId, SessionId, Entity<InputState>)>,
    /// The workspace whose status note is being written, and its field.
    noting: Option<(WorkspaceId, Entity<InputState>)>,
    /// The workspace whose sidebar folder is being edited, and its field.
    foldering: Option<(WorkspaceId, Entity<InputState>)>,
    /// The workspace choosing an existing folder or starting a new one.
    folder_picker: Option<(
        WorkspaceId,
        Entity<SelectState<SearchableVec<FolderOption>>>,
    )>,
    /// A project or archived workspace asked to be removed once; the
    /// second click removes it.
    removing: Option<Removal>,
}

impl SessionSidebar {
    pub fn new(rows: Vec<SessionRow>, search: Entity<InputState>, local_paths: bool) -> Self {
        Self {
            projects: Vec::new(),
            rows,
            selected: None,
            selected_project: None,
            unlisted: 0,
            archived_open: true,
            snoozed_open: false,
            snoozing: false,
            collapsed_folders: Default::default(),
            session_list: ListState::new(0, ListAlignment::Top, px(600.)),
            entries: Vec::new(),
            row_order: Vec::new(),
            batch: Selection::default(),
            selecting: false,
            folder_targets: Vec::new(),
            moving: std::collections::HashMap::new(),
            moves: 0,
            account: None,
            search,
            search_query: String::new(),
            local_paths,
            place: Place::Workspace,
            inbox_unread: false,
            seen: ginka_ui::seen::Seen::default(),
            muted: std::collections::BTreeMap::new(),
            status: ginka_ui::workspace::StatusFilter::All,
            menu_for: None,
            project_menu_for: None,
            labelling: None,
            renaming: None,
            noting: None,
            foldering: None,
            folder_picker: None,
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

    /// Apply the current conversation query from the search input.
    pub fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.search_query != query {
            self.search_query = query;
            cx.notify();
        }
    }

    /// Say which login the next prompt runs on, and how much of its window
    /// is left, for the footer. `None` when nothing is known yet.
    pub fn set_account(
        &mut self,
        account: Option<(String, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        if self.account != account {
            self.account = account;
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
        self.rows = rows;
        // What is on screen is being read: its latest ending is seen.
        if self.place == Place::Workspace
            && let Some(row) = self
                .selected
                .as_ref()
                .and_then(|selected| self.rows.iter().find(|row| &row.workspace == selected))
        {
            self.seen.mark_seen(row);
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

    /// Whether the contextual sessions column should be visible.
    pub fn has_project_selection(&self) -> bool {
        self.selected_project.is_some() && self.place == Place::Workspace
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

    /// One of the fixed places in the rail: an icon and a word, lit while it
    /// is the one on screen.
    fn place_row(
        &self,
        place: Place,
        icon: Icon,
        label: String,
        hint: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        let on = self.place == place;
        h_flex()
            .id(SharedString::from(format!("place:{place:?}")))
            .w_full()
            .px_2p5()
            .py_1p5()
            .gap_2()
            .items_center()
            .rounded(px(tokens.radius.row))
            .cursor_pointer()
            .when(on, |this| this.bg(tokens.colors().row_active()))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.open(place, cx)))
            .child(icon.size_3p5().text_color(if on {
                tokens.colors().text_primary
            } else {
                tokens.colors().text_muted
            }))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(if on {
                        tokens.colors().text_primary
                    } else {
                        tokens.colors().text_secondary
                    })
                    .child(label),
            )
            .when(place == Place::Inbox && self.inbox_unread, |this| {
                this.child(div().size(px(7.)).rounded_full().bg(tokens.colors().accent))
            })
            .children(hint.map(|hint| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(hint)
            }))
    }

    /// The rows as they stand, for the palette to offer.
    pub fn rows(&self) -> &[SessionRow] {
        &self.rows
    }

    /// Select a workspace by name, which is how the palette switches to one.
    pub fn select_workspace(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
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
        let Some(project) = self.selected_project.clone() else {
            return;
        };
        let rows: Vec<SessionRow> = self
            .rows
            .iter()
            .filter(|row| self.status.admits(row.state))
            .cloned()
            .collect();
        let visible = ginka_ui::workspace::visible_sessions_with_folders(
            &rows,
            &project,
            &self.search_query,
            &self.collapsed_folders,
        );
        if let Some(next) =
            ginka_ui::workspace::adjacent_session(&visible, self.selected.as_ref(), forward)
        {
            self.select_workspace(&next, cx);
        }
    }

    /// Select one of the first nine rows currently visible in the session list.
    pub fn select_shortcut(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(project) = self.selected_project.as_ref() else {
            return;
        };
        // The rows the list shows, which the status filter narrows too: a
        // chord must never pick a row the reader cannot see.
        let rows: Vec<SessionRow> = self
            .rows
            .iter()
            .filter(|row| self.status.admits(row.state))
            .cloned()
            .collect();
        let Some(workspace) = ginka_ui::workspace::session_shortcuts_with_folders(
            &rows,
            project,
            &self.search_query,
            &self.collapsed_folders,
        )
        .get(index)
        .cloned() else {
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
        self.foldering = None;
        self.folder_targets.clear();
        cx.notify();
    }

    /// The app's own header: what this is, and the two things a header is
    /// for — finding a workspace, and making one.
    /// The front door for a conversation.
    ///
    /// Above the list rather than beside the composer: starting a new one is
    /// the first thing a reader does with this window, and a control they have
    /// to find inside the last conversation is a control they do not find.
    fn new_chat(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        // Inset by the search field's own margin and set a step below it, so
        // the row's hover reads as a row of the list and not as a band welded
        // to the field above; the icon lines up with the search glyph.
        div().w_full().px_2().pt_1p5().child(
            h_flex()
                .id("new-chat")
                .w_full()
                .px_2()
                .py_1p5()
                .gap_2()
                .items_center()
                .rounded(px(tokens.radius.row))
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .child(
                    Icon::empty()
                        .path(ginka_ui::assets::icon::SQUARE_PEN)
                        .size_4()
                        .text_color(tokens.colors().text_secondary),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(tokens.colors().text_primary)
                        .child(rust_i18n::t!("sidebar.new_chat").to_string()),
                )
                .on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(SidebarEvent::NewChatRequested);
                })),
        )
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        h_flex()
            .w_full()
            .px_3()
            .py_2p5()
            .gap_2()
            .items_center()
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(tokens.colors().text_primary)
                    .child("ginka"),
            )
            .child(
                Icon::new(IconName::ChevronDown)
                    .size_3()
                    .text_color(tokens.colors().text_muted),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("focus-session-search")
                    .p_1()
                    .rounded(px(tokens.radius.control()))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .child(
                        Icon::new(IconName::Search)
                            .size_4()
                            .text_color(tokens.colors().text_muted),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.search.read(cx).focus_handle(cx).focus(window, cx);
                    })),
            )
            .child(
                div()
                    .id("header-new-chat")
                    .cursor_pointer()
                    .child(
                        Icon::new(IconName::Plus)
                            .size_4()
                            .text_color(tokens.colors().text_secondary),
                    )
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::NewChatRequested);
                    })),
            )
    }

    /// A small muted label over a run of rows.
    fn section(&self, label: String, cx: &App) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        bgpui_kit::section_label(label, &tokens.as_shared())
    }

    /// The `Projects` label, with the way to add one beside it.
    ///
    /// Next to the heading rather than only in the empty state: a reader with
    /// one project registered wants the second one added from the same place,
    /// and an empty state is by definition not there any more once they do.
    fn projects_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        h_flex()
            .w_full()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .child(self.section(rust_i18n::t!("sidebar.projects").to_string(), cx)),
            )
            .when(self.local_paths, |this| {
                this.child(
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
            })
    }

    /// The heading a project's workspaces hang under, and the way to aim a new
    /// chat at it.
    fn project_header(
        &self,
        project: ProjectName,
        label: SharedString,
        index: usize,
        count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        // The project rail and the session list are separate navigation
        // levels, so both stay selected while a conversation is open.
        let selected =
            self.place == Place::Workspace && self.selected_project.as_ref() == Some(&project);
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
            let (rename, up, down) = (project.clone(), project.clone(), project.clone());
            let current = label.clone();
            let mut items = vec![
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
            ];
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
            // MonoCode's per-project mute: a choice of how long, or the way
            // back once it is on.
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
                    items.push(
                        menu_item(
                            &tokens,
                            format!("project-mute:{}:{choice:?}", project.0),
                            Icon::new(IconName::Bell),
                            label,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.project_menu_for = None;
                            cx.emit(SidebarEvent::MuteProject {
                                project: mute.clone(),
                                until: Some(choice.until(chrono::Utc::now().timestamp())),
                            });
                        })),
                    );
                }
            }
            // Forgetting is not deleting: the checkout stays, and adding the
            // folder again brings the project back. Still asked twice, since
            // its conversations go from the rail with it.
            let armed = self.removing == Some(Removal::Project(project.clone()));
            let remove = project.clone();
            items.push(
                menu_item(
                    &tokens,
                    format!("project-remove:{}", project.0),
                    Icon::new(IconName::Delete),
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
            floating_menu(
                &tokens,
                items,
                cx.listener(|this, _, _, cx| {
                    this.project_menu_for = None;
                    this.removing = None;
                    cx.notify();
                }),
            )
            .into_any_element()
        });
        let toggle = project.clone();
        v_flex()
            .w_full()
            .child(self.project_row(project, label, selected, menu, toggle, cx))
            .into_any_element()
    }

    /// The rail's row for one project, with the ⋯ that opens its menu.
    fn project_row(
        &self,
        project: ProjectName,
        label: SharedString,
        selected: bool,
        menu: Option<AnyElement>,
        toggle: ProjectName,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let menu_open = menu.is_some();
        h_flex()
            .id(SharedString::from(format!("project:{}", project.0)))
            .w_full()
            .px_2p5()
            .py_1p5()
            .gap_2()
            .items_center()
            .rounded(px(tokens.radius.row))
            .cursor_pointer()
            .when(selected, |this| this.bg(tokens.colors().row_active()))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.select_project(project.clone(), cx)))
            .child(
                Icon::new(IconName::Folder)
                    .size_3p5()
                    .text_color(tokens.colors().text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(if selected {
                        tokens.colors().text_primary
                    } else {
                        tokens.colors().text_secondary
                    })
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .id(SharedString::from(format!("project-menu:{}", toggle.0)))
                    .flex_shrink_0()
                    .px_0p5()
                    .rounded(px(tokens.radius.control()))
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .cursor_pointer()
                    .when(menu_open, |this| this.bg(tokens.colors().row_active()))
                    .hover(|this| this.bg(tokens.colors().row_active()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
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
    }

    /// Start renaming a project in the rail, with its name in a focused field.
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

    /// Header for the session list beside the project rail.
    fn workspace_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        h_flex()
            .w_full()
            .h(px(44.))
            .px_3()
            .items_center()
            .border_b_1()
            .border_color(tokens.colors().border_subtle)
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .font_semibold()
                    .text_color(tokens.colors().text_primary)
                    .child(rust_i18n::t!("sidebar.workspace").to_string()),
            )
            .child(
                div()
                    .id("workspace-new-chat")
                    .p_1()
                    .rounded(px(tokens.radius.control()))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .child(
                        Icon::new(IconName::Plus)
                            .size_4()
                            .text_color(tokens.colors().text_secondary),
                    )
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(SidebarEvent::NewChatRequested);
                    })),
            )
    }

    /// The status pill, or the relative time when nothing is running.
    fn status(&self, row: &SessionRow, cx: &App) -> impl IntoElement {
        let tokens = Tokens::global(cx);
        let color = match row.state {
            AgentState::Working => tokens.colors().status_working,
            AgentState::NeedsAttention => tokens.colors().status_attention,
            AgentState::Idle => tokens.colors().text_muted,
        };

        h_flex()
            .gap_1p5()
            .items_center()
            .when_some(row.state.label(), |this, label| {
                this.child(div().size_1p5().rounded_full().bg(color))
                    .child(div().text_xs().text_color(color).child(label))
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
        let tokens = Tokens::global(cx);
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
                .rounded(px(tokens.radius.control()))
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
        let actions = menu_open.then(|| self.row_actions(row, cx));
        let folder_controls = self.folder_controls(row, cx);
        let tokens = Tokens::global(cx);
        let selected = self.selected.as_ref() == Some(&row.workspace);
        let branch = row.branch_worth_showing();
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

        let menu_workspace = row.workspace.clone();
        let check_workspace = row.workspace.clone();
        let checked = self.batch.contains(&row.workspace);

        v_flex()
            .w_full()
            // Indented under the project heading: the indent is what says
            // these belong to it. Padding on the outside rather than a margin
            // on the row, so the row is the column's width less the indent
            // instead of the column's width pushed right past its edge.
            .pl_3()
            .child(
                v_flex()
                    .id(("session", index))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_0p5()
                    .rounded(px(tokens.radius.row))
                    .when(selected || checked, |this| {
                        this.bg(tokens.colors().row_active())
                    })
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.modifiers().shift && this.selected_project.is_some() {
                            this.batch.range(&workspace, &this.row_order);
                            this.selecting = true;
                            cx.notify();
                        } else if this.selecting {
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
                            .when(self.selecting, |this| {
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
                            })
                            .child(row.agent.glyph().size_3p5().text_color(if selected {
                                tokens.colors().text_secondary
                            } else {
                                tokens.colors().text_muted
                            }))
                            .child(match rename_field {
                                Some(field) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ginka_ui::field::input(&field))
                                    .into_any_element(),
                                None => div()
                                    .flex_1()
                                    .text_sm()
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
                                        .rounded(px(tokens.radius.control()))
                                        .bg(tokens.colors().accent.opacity(0.18))
                                        .text_xs()
                                        .text_color(tokens.colors().accent)
                                        .child(rust_i18n::t!("sidebar.unseen").to_string()),
                                )
                            })
                            .children(self.pull_request_mark(index, row, cx))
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
                                        .rounded(px(tokens.radius.control()))
                                        .bg(tokens.colors().row_active())
                                        .text_xs()
                                        .text_color(tokens.colors().text_secondary)
                                        .child(
                                            rust_i18n::t!("sidebar.queued", count = row.queued)
                                                .to_string(),
                                        ),
                                )
                            })
                            .child(self.status(row, cx))
                            .child(
                                div()
                                    .id(("session-menu", index))
                                    .flex_shrink_0()
                                    .px_0p5()
                                    .rounded(px(tokens.radius.control()))
                                    .cursor_pointer()
                                    .when(menu_open, |this| this.bg(tokens.colors().row_active()))
                                    .hover(|this| this.bg(tokens.colors().row_active()))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.snoozing = false;
                                        this.menu_for = (this.menu_for.as_ref()
                                            != Some(&menu_workspace))
                                        .then(|| menu_workspace.clone());
                                        cx.notify();
                                    }))
                                    .child(
                                        Icon::new(IconName::Ellipsis)
                                            .size_3p5()
                                            .text_color(tokens.colors().text_muted),
                                    )
                                    .children(actions),
                            ),
                    )
                    .when(branch || row.status.dirty || row.status.conflict, |this| {
                        this.child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .when(branch, |this| {
                                    this.child(
                                        Icon::empty()
                                            .path(ginka_ui::assets::icon::GIT_BRANCH)
                                            .size_3()
                                            .text_color(tokens.colors().text_muted),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .text_color(tokens.colors().text_muted)
                                            // Paths and branches carry their meaning in
                                            // the tail, so the head is what gets
                                            // dropped.
                                            .truncate()
                                            .child(row.branch.clone()),
                                    )
                                })
                                .when(!branch, |this| this.child(div().flex_1()))
                                .when(row.status.conflict, |this| {
                                    this.child(
                                        div()
                                            .text_xs()
                                            .text_color(tokens.colors().status_error)
                                            .child("!"),
                                    )
                                })
                                .when(row.status.dirty && !row.status.conflict, |this| {
                                    // An unlabelled dot: the sidebar has no room for
                                    // the word, and "there are changes here" is the
                                    // whole message.
                                    this.child(
                                        div()
                                            .size_1p5()
                                            .rounded_full()
                                            .bg(tokens.colors().status_attention),
                                    )
                                })
                                .children(row.divergence().map(|summary| {
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(summary)
                                })),
                        )
                    })
                    .children(folder_controls)
                    .children(row.snoozed_until.map(|until| {
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(
                                rust_i18n::t!(
                                    "sidebar.snoozed_until",
                                    until =
                                        ginka_ui::snooze::until_label(until, chrono::Local::now())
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
                    }),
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

    /// Where the selected project stands in the rail, for the palette.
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
        if !ginka_ui::folders::valid_targets(&targets, &self.row_order) {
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

    fn batch_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let targets = self.batch.targets(&self.row_order);
        let count = targets.len();
        h_flex()
            .px_2()
            .gap_1()
            .flex_wrap()
            .child(
                Button::new("select-workspaces")
                    .ghost()
                    .small()
                    .disabled(self.selected_project.is_none())
                    .label(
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
                        this.foldering = None;
                        this.folder_targets.clear();
                        cx.notify();
                    })),
            )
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
                    .disabled(!ginka_ui::folders::valid_targets(&targets, &self.row_order))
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
                        if !ginka_ui::folders::valid_targets(&targets, &this.row_order) {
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
                    .disabled(!ginka_ui::folders::valid_targets(&targets, &self.row_order))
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
                        if !ginka_ui::folders::valid_targets(&targets, &this.row_order) {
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
                        .disabled(!ginka_ui::folders::valid_targets(&targets, &self.row_order))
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
        let tokens = Tokens::global(cx).clone();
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
                choices,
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
                Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN),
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
            menu_item(
                &tokens,
                format!("forget:{key}"),
                Icon::new(IconName::Delete),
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
            resolve
                .into_iter()
                .chain(rename)
                .chain([note, folder])
                .chain(copy_id)
                .chain([pin, snooze, archive])
                .chain(forget),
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
        let item = div().w_full().pb_0p5();
        match entry {
            Entry::Project(name) => {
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
                item.child(self.project_header(name, label, position, count, cx))
                    .into_any_element()
            }
            Entry::Folder(project, name) => {
                let collapsed = self.collapsed_folders.is_collapsed(&project, &name);
                let searching = !self.search_query.trim().is_empty();
                let tokens = Tokens::global(cx);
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
            Entry::SnoozedHeading => item
                .pt_2()
                .child(
                    self.section_header(
                        "snoozed-header",
                        rust_i18n::t!("sidebar.snoozed", count = self.snoozed_count()).to_string(),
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
                        "archived-header",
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

    /// How many workspaces of the project in view are put aside.
    fn snoozed_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|row| self.shows_snoozed(row))
            .count()
    }

    /// Whether `row` belongs in the section of rows put aside.
    fn shows_snoozed(&self, row: &SessionRow) -> bool {
        !row.archived
            && row.snoozed_until.is_some()
            && ginka_ui::workspace::session_matches(row, &self.search_query)
            && self.selected_project.as_ref().is_none_or(|selected| {
                row.workspace
                    .parts()
                    .is_some_and(|(project, _)| &project == selected)
            })
    }

    /// A section's heading, with the chevron that says whether it is open.
    fn section_header(
        &self,
        id: &'static str,
        label: String,
        open: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let tokens = Tokens::global(cx);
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
        let mut controls = Vec::new();
        if let Some(picker) = folder_picker {
            controls.push(
                (div()
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.folder_picker = None;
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
        let tokens = Tokens::global(cx);
        let workspace = row.workspace.clone();
        let check_workspace = row.workspace.clone();
        let checked = self.batch.contains(&row.workspace);
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .id(("archived", index))
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(tokens.radius.row))
                    .when(checked, |this| this.bg(tokens.colors().row_active()))
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        if event.modifiers().shift && this.selected_project.is_some() {
                            this.batch.range(&workspace, &this.row_order);
                            this.selecting = true;
                            cx.notify();
                        } else if this.selecting {
                            this.batch.toggle(&workspace);
                            cx.notify();
                        }
                    }))
                    .when(self.selecting, |this| {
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
                    })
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
                                    .text_sm()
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
                            .px_2()
                            .py_0p5()
                            .rounded(px(tokens.radius.control()))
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
                            .px_2()
                            .py_0p5()
                            .rounded(px(tokens.radius.control()))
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
        let tokens = Tokens::global(cx);
        div()
            .w_full()
            .px_3()
            .py_1p5()
            .text_xs()
            .text_color(tokens.colors().text_muted)
            .child(rust_i18n::t!("sidebar.empty.title").to_string())
    }

    /// The plan label `docs/ui.md` §3.2 reserves: the login in use, and its
    /// headroom under it. The device line stands in until a login is known.
    fn footer(&self, cx: &App) -> impl IntoElement {
        let tokens = Tokens::global(cx);
        let (title, detail) = match &self.account {
            Some((label, headroom)) => (
                label.clone(),
                headroom
                    .clone()
                    .unwrap_or_else(|| rust_i18n::t!("sidebar.footer.device").to_string()),
            ),
            None => (
                rust_i18n::t!("sidebar.footer.device").to_string(),
                String::new(),
            ),
        };
        h_flex()
            .w_full()
            .px_3()
            .py_2p5()
            .gap_2p5()
            .items_center()
            .border_t_1()
            .border_color(tokens.colors().border_subtle)
            .child(
                div()
                    .size_7()
                    .rounded_full()
                    .bg(tokens.colors().accent.opacity(0.25))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(tokens.colors().text_primary)
                    .child("G"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .truncate()
                            .child(detail),
                    ),
            )
    }
}

impl Render for SessionSidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::global(cx).clone();
        let border = tokens.colors().border_subtle;
        let sidebar_bg = tokens.colors().bg_sidebar;

        let mut active: Vec<(usize, SessionRow)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.archived && row.snoozed_until.is_none())
            .filter(|(_, row)| self.status.admits(row.state))
            .filter(|(_, row)| ginka_ui::workspace::session_matches(row, &self.search_query))
            .map(|(index, row)| (index, row.clone()))
            .collect();
        // Share the folder and attention order with keyboard navigation;
        // equal ranks keep their insertion order.
        active.sort_by(|(_, left), (_, right)| left.compare_list(right));
        // Grouped under their projects, which is also what orders the projects:
        // the one with an agent working in it rises the way a row does.
        let active_rows: Vec<SessionRow> = active.iter().map(|(_, row)| row.clone()).collect();
        let mut groups = tree(&self.projects, &active_rows)
            .into_iter()
            .map(|mut group| {
                // `tree` numbers rows within what it was given; a row element
                // is keyed by the index it has in the flat list.
                group.rows = group
                    .rows
                    .into_iter()
                    .map(|(within, row)| (active[within].0, row))
                    .collect();
                group
            })
            .collect::<Vec<_>>();
        if let Some(project) = &self.selected_project {
            groups.retain(|group| &group.name == project);
        }

        let selected_project_name = self.selected_project.clone();
        let archived: Vec<(usize, SessionRow)> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.archived)
            .filter(|(_, row)| ginka_ui::workspace::session_matches(row, &self.search_query))
            .filter(|(_, row)| {
                selected_project_name.as_ref().is_none_or(|selected| {
                    row.workspace
                        .parts()
                        .is_some_and(|(project, _)| &project == selected)
                })
            })
            .map(|(index, row)| (index, row.clone()))
            .collect();
        let archived_count = archived.len();
        let snoozed: Vec<usize> = (0..self.rows.len())
            .filter(|index| self.shows_snoozed(&self.rows[*index]))
            .collect();
        let no_matching_sessions = groups.iter().all(|group| group.rows.is_empty())
            && archived_count == 0
            && snoozed.is_empty();
        let headings = !(selected_project_name.is_some() && self.place == Place::Workspace);
        let archived_indices: Vec<usize> = archived.iter().map(|(index, _)| *index).collect();
        let entries = ginka_ui::session_list::entries_with_folders(
            &groups,
            headings,
            &archived_indices,
            self.archived_open,
            &self.collapsed_folders,
            !self.search_query.trim().is_empty(),
        );
        let entries = ginka_ui::session_list::with_snoozed(
            entries,
            &snoozed,
            // A search that finds only these should show them.
            self.snoozed_open || !self.search_query.trim().is_empty(),
        );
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
        self.batch.retain(&order);
        if !self.folder_targets.is_empty()
            && !ginka_ui::folders::valid_targets(&self.folder_targets, &order)
        {
            self.folder_picker = None;
            self.foldering = None;
            self.folder_targets.clear();
        }
        if order != self.row_order {
            if !self.row_order.is_empty() {
                let now = std::time::Instant::now();
                for (workspace, direction) in ginka_ui::motion::moved(&self.row_order, &order) {
                    self.moves += 1;
                    self.moving.insert(workspace, (direction, now, self.moves));
                }
            }
            self.row_order = order;
        }
        self.moving
            .retain(|_, (_, started, _)| started.elapsed() < ginka_ui::motion::REORDER);
        self.entries = entries;

        let project_rows = self.projects.clone();
        let selected_project = selected_project_name.is_some() && self.place == Place::Workspace;
        let settings_hint = if cfg!(target_os = "macos") {
            "⌘,"
        } else {
            "Ctrl ,"
        };
        let board = self.place_row(
            Place::Board,
            Icon::empty().path(ginka_ui::assets::icon::BOARD),
            rust_i18n::t!("nav.board").to_string(),
            None,
            cx,
        );
        let inbox = self.place_row(
            Place::Inbox,
            Icon::new(IconName::Inbox),
            rust_i18n::t!("nav.inbox").to_string(),
            None,
            cx,
        );
        let notes = self.place_row(
            Place::Notes,
            Icon::empty().path(ginka_ui::assets::icon::NOTEBOOK),
            rust_i18n::t!("nav.notes").to_string(),
            None,
            cx,
        );
        let settings = self.place_row(
            Place::Settings,
            Icon::new(IconName::Settings),
            rust_i18n::t!("nav.settings").to_string(),
            Some(settings_hint),
            cx,
        );

        // The theme is changed often enough, and seen at once, that it has a
        // button of its own beside Settings: a moon while it is light, a sun
        // while it is dark, the way the switch it makes reads.
        let light = tokens.colors().light();
        let appearance_toggle = div()
            .id("appearance-toggle")
            .flex_shrink_0()
            .p_1p5()
            .rounded(px(tokens.radius.control()))
            .cursor_pointer()
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .tooltip(|window, cx| {
                gpui_component::tooltip::Tooltip::new(
                    rust_i18n::t!("palette.appearance.toggle").to_string(),
                )
                .build(window, cx)
            })
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::ToggleAppearance)))
            .child(
                Icon::new(if light { IconName::Moon } else { IconName::Sun })
                    .size_3p5()
                    .text_color(tokens.colors().text_muted),
            );

        h_flex()
            .size_full()
            .border_r_1()
            .border_color(border)
            .child(
                v_flex()
                    .w(ginka_ui::layout::PROJECT_RAIL_WIDTH)
                    .h_full()
                    .flex_shrink_0()
                    // Kept free for the window's own controls, which the
                    // shell lays over this strip.
                    .pt(ginka_ui::layout::HEADER_HEIGHT)
                    .bg(sidebar_bg)
                    .border_r_1()
                    .border_color(border)
                    .child(self.header(cx))
                    .child(
                        v_flex()
                            .px_1p5()
                            .pb_1()
                            .gap_0p5()
                            .child(board)
                            .child(inbox)
                            .child(notes),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .px_1p5()
                            .gap_0p5()
                            .overflow_y_scrollbar()
                            .child(self.projects_section(cx))
                            .when(project_rows.is_empty(), |this| {
                                this.child(self.no_projects(cx))
                            })
                            .children({
                                let count = project_rows.len();
                                project_rows
                                    .into_iter()
                                    .enumerate()
                                    .map(|(index, project)| {
                                        self.project_header(
                                            project.name,
                                            project.label,
                                            index,
                                            count,
                                            cx,
                                        )
                                        .into_any_element()
                                    })
                                    .collect::<Vec<_>>()
                            }),
                    )
                    .child(
                        h_flex()
                            .px_1p5()
                            .py_1p5()
                            .gap_1()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(settings))
                            .child(appearance_toggle),
                    ),
            )
            .when(selected_project, |this| {
                this.child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .bg(tokens.colors().bg_window.opacity(0.34))
                        .child(self.workspace_header(cx))
                        .child(
                            h_flex()
                                .h(px(36.))
                                .mx_2()
                                .mt_2()
                                .px_2()
                                .gap_2()
                                .items_center()
                                .rounded(px(tokens.radius.control()))
                                .bg(tokens.colors().row_hover())
                                .child(
                                    Icon::new(IconName::Search)
                                        .size_3p5()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(ginka_ui::field::input(&self.search)),
                                )
                                .child(
                                    div()
                                        .id("session-status-filter")
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(tokens.radius.control()))
                                        .cursor_pointer()
                                        .when(
                                            self.status != ginka_ui::workspace::StatusFilter::All,
                                            |this| this.bg(tokens.colors().row_active()),
                                        )
                                        .hover(|this| this.bg(tokens.colors().row_active()))
                                        .text_xs()
                                        .text_color(tokens.colors().text_secondary)
                                        .child(self.status.label())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.status = this.status.next();
                                            cx.notify();
                                        })),
                                )
                                .when(!self.search_query.is_empty(), |this| {
                                    this.child(
                                        div()
                                            .id("clear-session-search")
                                            .p_1()
                                            .rounded(px(tokens.radius.control()))
                                            .cursor_pointer()
                                            .hover(|this| this.bg(tokens.colors().row_active()))
                                            .child(
                                                Icon::new(IconName::Close)
                                                    .size_3()
                                                    .text_color(tokens.colors().text_muted),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.search.update(cx, |search, cx| {
                                                    search.set_value("", window, cx)
                                                });
                                            })),
                                    )
                                }),
                        )
                        .child(self.batch_actions(cx))
                        .child(self.new_chat(cx))
                        .child(
                            v_flex()
                                .id("session-list")
                                .flex_1()
                                .min_h_0()
                                .px_1p5()
                                .when(no_matching_sessions, |this| {
                                    this.child(
                                        div()
                                            .px_3()
                                            .py_2()
                                            .text_xs()
                                            .text_color(tokens.colors().text_muted)
                                            .child(if self.search_query.trim().is_empty() {
                                                rust_i18n::t!("sidebar.sessions.empty").to_string()
                                            } else {
                                                rust_i18n::t!("sidebar.sessions.no_match")
                                                    .to_string()
                                            }),
                                    )
                                })
                                .child(
                                    list(
                                        self.session_list.clone(),
                                        cx.processor(|this, index: usize, _window, cx| {
                                            this.session_entry(index, cx)
                                        }),
                                    )
                                    .flex_1()
                                    .size_full(),
                                ),
                        )
                        .child(self.footer(cx)),
                )
            })
    }
}

/// A menu of a row's actions, floating under the button that opened it.
///
/// Drawn over the list rather than into it: a menu that pushed the rows
/// below it down would move the row the pointer was about to click.
fn floating_menu(
    tokens: &Tokens,
    items: impl IntoIterator<Item = Stateful<Div>>,
    dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Deferred {
    deferred(
        anchored()
            .anchor(Anchor::TopRight)
            .snap_to_window_with_margin(px(8.))
            .child(ginka_ui::motion::rise_in(
                "row-menu",
                v_flex()
                    .mt_1()
                    .min_w(px(168.))
                    .p_1()
                    .gap_0p5()
                    .rounded(px(tokens.radius.card))
                    .bg(tokens.colors().popover())
                    .border_1()
                    .border_color(tokens.colors().border_strong)
                    .shadow_lg()
                    .on_mouse_down_out(dismiss)
                    .children(items),
            )),
    )
    .with_priority(1)
}

/// One action of a [`floating_menu`].
fn menu_item(tokens: &Tokens, id: String, icon: Icon, label: String) -> Stateful<Div> {
    h_flex()
        .id(SharedString::from(id))
        .w_full()
        .px_2()
        .py_1p5()
        .gap_2()
        .items_center()
        .rounded(px(tokens.radius.control()))
        .text_sm()
        .text_color(tokens.colors().text_primary)
        .cursor_pointer()
        .hover(|this| this.bg(tokens.colors().row_hover()))
        .child(icon.size_3p5().text_color(tokens.colors().text_muted))
        .child(label)
}
