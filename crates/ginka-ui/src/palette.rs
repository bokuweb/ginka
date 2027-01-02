//! The command palette: every action reachable by typing its name.
//!
//! `docs/ui.md` §6 asks that no action be mouse-only, which is a promise about
//! this list rather than about any one view: an action that is not here is one
//! a keyboard cannot reach. The entries are built from what the window
//! currently is — an open panel offers to close — so the palette never offers
//! something that would do nothing.
//!
//! Matching is `nucleo`, the same matcher as the file finder, so a palette and
//! a quick-open behave the same way under the same typing.

use crate::layout::{Layout, Panel};
use crate::surface::Surface;
use crate::workspace::SessionRow;
use ginka_protocol::{SessionId, WorkspaceId};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher};

/// What choosing an entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Do one of the sidebar row menu's actions to the selected workspace.
    Row(RowAction),
    /// Do one of the project menu's actions to the selected project.
    Project(ProjectAction),
    /// Show the agents board across projects.
    OpenBoard,
    /// Show the next conversation in the session list.
    NextSession,
    /// Show the previous conversation in the session list.
    PreviousSession,
    /// Close every conversation tab.
    CloseAllTabs,
    /// Open or close one of the window's panels.
    TogglePanel(Panel),
    /// Put every panel away, or bring them back.
    ConversationAlone,
    /// Give the workspace on screen a window of its own, or take it back to the
    /// main one.
    PopOut,
    /// Show this much of a turn still going.
    ShowSteps(ginka_core::settings::Steps),
    /// Paint windows of this appearance with a theme, by its file's name; the
    /// one that comes with Ginka is `None`.
    Theme(Option<String>, crate::theme::ThemeAppearance),
    /// Show a surface in the right panel, opening it if it is closed.
    ShowSurface(Surface),
    /// Start another shell in the dock.
    NewTerminal,
    /// Split the active terminal pane, or return to one pane.
    ToggleTerminalSplit,
    /// Move keyboard input to the other visible terminal pane.
    FocusOtherTerminalPane,
    /// Find text in the active terminal's bounded history.
    FindTerminal,
    /// Copy the active terminal's visible output to the clipboard.
    CopyTerminalOutput,
    /// Copy the last lines of the terminal's output, scrollback included.
    CopyTerminalContext,
    /// Quote the active terminal selection into the chat composer.
    QuoteTerminalSelection,
    /// Quote the selected transcript text into the chat composer.
    QuoteTranscriptSelection,
    /// Move to the next terminal tab.
    NextTerminal,
    /// Move to the previous terminal tab.
    PreviousTerminal,
    /// Return the active terminal from history to live output.
    TerminalToLive,
    /// Ask to close the active daemon-owned terminal.
    CloseTerminal,
    /// Build or refresh semantic search for the selected workspace.
    IndexWorkspace,
    /// Choose files for the next prompt.
    AttachFiles,
    /// Put the prompt being written aside, or bring the last one back.
    StashPrompt,
    /// Find persisted text in the open conversation.
    FindTranscript,
    /// Show or hide the open conversation's prompt outline.
    TogglePromptOutline,
    /// Return to the previous project or session visit.
    NavigateBack,
    /// Return to the next project or session visit.
    NavigateForward,
    /// Select a workspace in the sidebar.
    Switch(WorkspaceId),
    /// Show a conversation in the selected workspace.
    SwitchConversation(SessionId),
    /// Run a saved shell command in a new terminal, or send a saved prompt.
    RunQuick(ginka_protocol::model::QuickCommand),
    /// Switch between the dark and the light theme.
    ToggleAppearance,
    /// Search conversations and files at once.
    SearchEverywhere,
    /// Bring in a conversation started in an agent's own CLI.
    ResumeFromCli,
    /// Look for conversations started in an agent's own CLI in every
    /// directory, and bring a directory's in.
    ImportFromCli,
    /// Carry the conversation on in the agent's own CLI, in a terminal tab.
    OpenInCli,
    /// Copy the command that does so, for a terminal of the reader's own.
    CopyCliCommand,
    /// Copy a link to the conversation on screen.
    CopyConversationLink,
    /// Copy a link that puts what is in the composer in another one; `true`
    /// names the repository, the agent and the model too.
    CopyPromptLink(bool),
    /// Open a window on another machine's daemon.
    OpenHost(String),
}

/// Copying what is in the composer as a link, while there is something;
/// `placed` says there is a repository to name.
pub fn prompt_link_entries(written: bool, placed: bool) -> Vec<Entry> {
    [("plain", false), ("placed", true)]
        .into_iter()
        .filter(|(_, whole)| written && (placed || !whole))
        .map(|(id, whole)| Entry {
            id: format!("prompt-link:{id}"),
            label: rust_i18n::t!(format!("palette.prompt_link.{id}")).to_string(),
            hint: None,
            command: Command::CopyPromptLink(whole),
        })
        .collect()
}

/// A window on each of the other machines there are; not on `current`, the
/// one this window is already for.
pub fn host_entries(names: &[String], current: Option<&str>) -> Vec<Entry> {
    names
        .iter()
        .filter(|name| Some(name.as_str()) != current)
        .map(|name| Entry {
            id: format!("host:{name}"),
            label: rust_i18n::t!("palette.host.open", name = name).to_string(),
            hint: None,
            command: Command::OpenHost(name.clone()),
        })
        .collect()
}

/// The sidebar row menu's actions, offered here so a keyboard reaches them
/// too (`docs/ui.md` §6). Deleting a conversation is left to the menu, whose
/// second click is the confirmation the palette has no place for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    /// Give the selected conversation a title of the reader's own.
    Rename,
    /// Carry the selected conversation on in another workspace.
    Move,
    /// Write or clear the selected workspace's status note.
    StatusNote,
    /// Move the selected workspace to a named sidebar folder or ungroup it.
    Folder,
    /// Pin or unpin the selected workspace.
    TogglePin,
    /// Put the selected workspace aside for a while.
    Snooze(crate::snooze::SnoozeFor),
    /// Bring the selected workspace back from being put aside.
    Wake,
    /// Move the selected workspace to the archived section.
    Archive,
    /// Hand the selected workspace's merge conflicts to an agent.
    ResolveConflicts,
}

/// The row actions that apply to `row`, the workspace selected in the
/// sidebar: renaming needs a conversation, resolving needs conflicts, and an
/// archived row has only its own controls.
pub fn row_entries(row: Option<&SessionRow>) -> Vec<Entry> {
    let Some(row) = row.filter(|row| !row.archived) else {
        return Vec::new();
    };
    let entry = |id: &str, key: &str, action: RowAction| Entry {
        id: format!("row:{id}"),
        label: rust_i18n::t!(key).to_string(),
        hint: None,
        command: Command::Row(action),
    };
    let mut entries = Vec::new();
    if row.status.conflict {
        entries.push(entry(
            "resolve",
            "palette.row.resolve",
            RowAction::ResolveConflicts,
        ));
    }
    if row.session.is_some() {
        entries.push(entry("rename", "palette.row.rename", RowAction::Rename));
    }
    if crate::moving::can_move(row) {
        entries.push(entry("move", "palette.row.move", RowAction::Move));
    }
    if row.session.is_some() {
        for (id, command) in [
            ("open-cli", Command::OpenInCli),
            ("copy-cli", Command::CopyCliCommand),
            ("copy-link", Command::CopyConversationLink),
        ] {
            entries.push(Entry {
                id: format!("session:{id}"),
                label: rust_i18n::t!(format!("palette.session.{id}")).to_string(),
                hint: None,
                command,
            });
        }
    }
    entries.push(entry("note", "palette.row.note", RowAction::StatusNote));
    entries.push(entry("folder", "palette.row.folder", RowAction::Folder));
    entries.push(entry(
        "pin",
        if row.pinned {
            "palette.row.unpin"
        } else {
            "palette.row.pin"
        },
        RowAction::TogglePin,
    ));
    if row.snoozed_until.is_some() {
        entries.push(entry("wake", "palette.row.wake", RowAction::Wake));
    } else {
        entries.extend(crate::snooze::SnoozeFor::CHOICES.map(|choice| Entry {
            id: format!("row:snooze:{choice:?}"),
            label: rust_i18n::t!("palette.row.snooze", how_long = choice.label()).to_string(),
            hint: None,
            command: Command::Row(RowAction::Snooze(choice)),
        }));
    }
    entries.push(entry("archive", "palette.row.archive", RowAction::Archive));
    entries
}

/// The project menu's actions, offered here for a keyboard. Removing a
/// project is left to the menu, whose second click is its confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectAction {
    /// Name a branch and cut a worktree on it in the selected project.
    NewWorktree,
    /// Show the selected project under another name.
    Rename,
    /// Put the selected project one place earlier in the sidebar.
    MoveUp,
    /// Put the selected project one place later in the sidebar.
    MoveDown,
    /// Mute the selected project's notifications for a while.
    Mute(crate::notify::MuteFor),
    /// Lift the selected project's mute.
    Unmute,
}

/// Where the selected project stands, for [`project_entries`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectPlace {
    /// Its position in the sidebar, 0 first.
    pub index: usize,
    /// How many projects the rail has.
    pub count: usize,
    /// Whether its notifications are muted now.
    pub muted: bool,
    /// Whether it is a git repository, and so can have worktrees.
    pub git: bool,
}

/// The project actions that apply to the selected project: moving only
/// where there is somewhere to move, muting or unmuting by its state.
pub fn project_entries(project: Option<ProjectPlace>) -> Vec<Entry> {
    let Some(project) = project else {
        return Vec::new();
    };
    let entry = |id: String, label: String, action: ProjectAction| Entry {
        id: format!("project:{id}"),
        label,
        hint: None,
        command: Command::Project(action),
    };
    let mut entries = vec![entry(
        "rename".into(),
        rust_i18n::t!("palette.project.rename").to_string(),
        ProjectAction::Rename,
    )];
    if project.git {
        entries.push(entry(
            "new-worktree".into(),
            rust_i18n::t!("palette.project.new_worktree").to_string(),
            ProjectAction::NewWorktree,
        ));
    }
    if project.index > 0 {
        entries.push(entry(
            "up".into(),
            rust_i18n::t!("palette.project.move_up").to_string(),
            ProjectAction::MoveUp,
        ));
    }
    if project.index + 1 < project.count {
        entries.push(entry(
            "down".into(),
            rust_i18n::t!("palette.project.move_down").to_string(),
            ProjectAction::MoveDown,
        ));
    }
    if project.muted {
        entries.push(entry(
            "unmute".into(),
            rust_i18n::t!("palette.project.unmute").to_string(),
            ProjectAction::Unmute,
        ));
    } else {
        for choice in crate::notify::MuteFor::CHOICES {
            let how_long = match choice {
                crate::notify::MuteFor::Hours(hours) => {
                    rust_i18n::t!("sidebar.action.mute_hours", hours = hours).to_string()
                }
                crate::notify::MuteFor::UntilResumed => {
                    rust_i18n::t!("sidebar.action.mute_forever").to_string()
                }
            };
            entries.push(entry(
                format!("mute:{choice:?}"),
                rust_i18n::t!("palette.project.mute", how_long = how_long).to_string(),
                ProjectAction::Mute(choice),
            ));
        }
    }
    entries
}

/// The saved commands the palette offers, where there is a workspace to run
/// them in: a shell command runs in a terminal there, a prompt is sent to
/// its conversation.
pub fn quick_command_entries(
    commands: &[ginka_protocol::model::QuickCommand],
    workspace_open: bool,
) -> Vec<Entry> {
    if !workspace_open {
        return Vec::new();
    }
    commands
        .iter()
        .map(|command| Entry {
            id: format!("quick:{}", command.id),
            label: match command.kind {
                ginka_protocol::model::QuickCommandKind::Shell => {
                    rust_i18n::t!("palette.quick.run", name = command.name).to_string()
                }
                ginka_protocol::model::QuickCommandKind::Prompt => {
                    rust_i18n::t!("palette.quick.send", name = command.name).to_string()
                }
            },
            hint: None,
            command: Command::RunQuick(command.clone()),
        })
        .collect()
}

/// Which contextual terminal actions can do something in the current window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalActions {
    /// Number of daemon terminals shown in the shared tab strip.
    pub tabs: usize,
    /// Whether the active viewport contains text worth copying.
    pub has_output: bool,
    /// Whether the active terminal has a non-empty mouse selection.
    pub has_selection: bool,
    /// Whether two terminal panes are currently visible.
    pub split: bool,
    /// Whether the active terminal is browsing older output.
    pub browsing_history: bool,
    /// Whether closing the active terminal is awaiting confirmation.
    pub close_armed: bool,
}

/// Terminal commands that are meaningful for the current tab and pane state.
pub fn terminal_entries(state: TerminalActions) -> Vec<Entry> {
    if state.tabs == 0 {
        return Vec::new();
    }
    let mut entries = vec![
        Entry {
            id: "terminal:split".into(),
            label: if state.split {
                rust_i18n::t!("terminal.split.close").to_string()
            } else {
                rust_i18n::t!("terminal.split.open").to_string()
            },
            hint: None,
            command: Command::ToggleTerminalSplit,
        },
        Entry {
            id: "terminal:find".into(),
            label: rust_i18n::t!("terminal.search.open").to_string(),
            hint: Some(keys("⌘F", "Ctrl+F").into()),
            command: Command::FindTerminal,
        },
        Entry {
            id: "terminal:close".into(),
            label: if state.close_armed {
                rust_i18n::t!("terminal.close.short").to_string()
            } else {
                rust_i18n::t!("terminal.close").to_string()
            },
            hint: None,
            command: Command::CloseTerminal,
        },
    ];
    if state.has_output {
        entries.insert(
            2,
            Entry {
                id: "terminal:copy-output".into(),
                label: rust_i18n::t!("terminal.copy_output").to_string(),
                hint: Some(crate::terminal::copy_shortcut(cfg!(target_os = "macos")).into()),
                command: Command::CopyTerminalOutput,
            },
        );
        entries.insert(
            3,
            Entry {
                id: "terminal:copy-context".into(),
                label: rust_i18n::t!("terminal.copy_context").to_string(),
                hint: None,
                command: Command::CopyTerminalContext,
            },
        );
    }
    if state.has_selection {
        entries.insert(
            4.min(entries.len()),
            Entry {
                id: "terminal:quote-selection".into(),
                label: rust_i18n::t!("terminal.quote_selection").to_string(),
                hint: None,
                command: Command::QuoteTerminalSelection,
            },
        );
    }
    if state.split {
        entries.push(Entry {
            id: "terminal:focus-other".into(),
            label: rust_i18n::t!("terminal.split.focus_other").to_string(),
            hint: None,
            command: Command::FocusOtherTerminalPane,
        });
    }
    if state.tabs > 1 {
        entries.extend([
            Entry {
                id: "terminal:next".into(),
                label: rust_i18n::t!("palette.terminal.next").to_string(),
                hint: Some(keys("⌘⇧]", "Ctrl+PageDown").into()),
                command: Command::NextTerminal,
            },
            Entry {
                id: "terminal:previous".into(),
                label: rust_i18n::t!("palette.terminal.previous").to_string(),
                hint: Some(keys("⌘⇧[", "Ctrl+PageUp").into()),
                command: Command::PreviousTerminal,
            },
        ]);
    }
    if state.browsing_history {
        entries.push(Entry {
            id: "terminal:live".into(),
            label: rust_i18n::t!("terminal.history.live.tooltip").to_string(),
            hint: None,
            command: Command::TerminalToLive,
        });
    }
    entries
}

/// Transcript actions that have a meaningful target in the current window.
pub fn transcript_entries(has_selection: bool) -> Vec<Entry> {
    has_selection
        .then(|| Entry {
            id: "transcript:quote-selection".into(),
            label: rust_i18n::t!("transcript.quote_selection").to_string(),
            hint: None,
            command: Command::QuoteTranscriptSelection,
        })
        .into_iter()
        .collect()
}

/// A shortcut as this platform's keyboard and its `bind_keys` have it.
fn keys(mac: &'static str, elsewhere: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        elsewhere
    }
}

/// What a run of the palette's lines acts on, in the order the runs are
/// listed. Conversations are last: they are the longest run, and the one most
/// likely to be reached by typing a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// The window: its panels, surfaces, history, search and theme.
    Window,
    /// The open conversation, its composer and its worktree.
    Workspace,
    /// What the reader saved to run again.
    Quick,
    /// The workspace's shells.
    Terminal,
    /// The selected project.
    Project,
    /// Somewhere else to go.
    Conversations,
}

impl Group {
    /// The locale key of the heading over the group.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Window => "palette.group.window",
            Self::Workspace => "palette.group.workspace",
            Self::Quick => "palette.group.quick",
            Self::Terminal => "palette.group.terminal",
            Self::Project => "palette.group.project",
            Self::Conversations => "palette.group.conversations",
        }
    }
}

impl Command {
    /// The run this command is listed in.
    pub fn group(&self) -> Group {
        match self {
            Self::TogglePanel(_)
            | Self::ShowSurface(_)
            | Self::OpenBoard
            | Self::NextSession
            | Self::PreviousSession
            | Self::CloseAllTabs
            | Self::NavigateBack
            | Self::NavigateForward
            | Self::SearchEverywhere
            | Self::ImportFromCli
            | Self::ToggleAppearance
            | Self::ConversationAlone
            | Self::PopOut
            | Self::ShowSteps(_)
            | Self::Theme(..)
            | Self::OpenHost(_) => Group::Window,
            Self::Row(_)
            | Self::QuoteTranscriptSelection
            | Self::IndexWorkspace
            | Self::AttachFiles
            | Self::StashPrompt
            | Self::FindTranscript
            | Self::TogglePromptOutline
            | Self::ResumeFromCli
            | Self::OpenInCli
            | Self::CopyCliCommand
            | Self::CopyConversationLink
            | Self::CopyPromptLink(_) => Group::Workspace,
            Self::RunQuick(_) => Group::Quick,
            Self::NewTerminal
            | Self::ToggleTerminalSplit
            | Self::FocusOtherTerminalPane
            | Self::FindTerminal
            | Self::CopyTerminalOutput
            | Self::CopyTerminalContext
            | Self::QuoteTerminalSelection
            | Self::NextTerminal
            | Self::PreviousTerminal
            | Self::TerminalToLive
            | Self::CloseTerminal => Group::Terminal,
            Self::Project(_) => Group::Project,
            Self::Switch(_) | Self::SwitchConversation(_) => Group::Conversations,
        }
    }
}

/// One line of the palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Stable across a filter, so a view can key an element by it.
    pub id: String,
    /// What the line says, already localized; the text the filter matches against.
    pub label: String,
    /// The keystroke that does the same thing, or where the entry leads.
    pub hint: Option<String>,
    /// What choosing the line does.
    pub command: Command,
}

/// Everything the palette can do, given the window as it currently is.
///
/// Workspaces come last: they are the longest run and the one the user is most
/// likely to reach by typing a name rather than by reading the list.
pub fn entries(
    layout: &Layout,
    rows: &[SessionRow],
    workspace_indexed: Option<bool>,
    session_open: bool,
    can_go_back: bool,
    can_go_forward: bool,
) -> Vec<Entry> {
    let mut all = Vec::new();
    for panel in Panel::ALL {
        let open = layout.is_open(*panel);
        all.push(Entry {
            id: format!("panel:{}", panel.label()),
            label: if open {
                rust_i18n::t!("palette.panel.close", panel = panel.title()).to_string()
            } else {
                rust_i18n::t!("palette.panel.open", panel = panel.title()).to_string()
            },
            hint: Some(shortcut(*panel).to_string()),
            command: Command::TogglePanel(*panel),
        });
    }
    all.push(Entry {
        id: "panel:conversation-alone".into(),
        label: rust_i18n::t!("palette.conversation_alone").to_string(),
        hint: None,
        command: Command::ConversationAlone,
    });
    for (steps, key) in [
        (ginka_core::settings::Steps::All, "palette.steps.all"),
        (ginka_core::settings::Steps::Failed, "palette.steps.failed"),
        (ginka_core::settings::Steps::Hidden, "palette.steps.hidden"),
    ] {
        all.push(Entry {
            id: key.into(),
            label: rust_i18n::t!(key).to_string(),
            hint: None,
            command: Command::ShowSteps(steps),
        });
    }
    for surface in Surface::ALL {
        all.push(Entry {
            id: format!("surface:{}", surface.label()),
            label: rust_i18n::t!("palette.surface", surface = surface.title()).to_string(),
            hint: None,
            command: Command::ShowSurface(*surface),
        });
    }
    // MonoCode's next/previous session: only where there is somewhere to go.
    if rows.iter().filter(|row| !row.archived).count() > 1 {
        all.push(Entry {
            id: "session:next".into(),
            label: rust_i18n::t!("palette.session.next").to_string(),
            hint: Some(keys("⌥⌘↓", "Alt+Shift+↓").into()),
            command: Command::NextSession,
        });
        all.push(Entry {
            id: "session:previous".into(),
            label: rust_i18n::t!("palette.session.previous").to_string(),
            hint: Some(keys("⌥⌘↑", "Alt+Shift+↑").into()),
            command: Command::PreviousSession,
        });
    }
    all.push(Entry {
        id: "place:board".into(),
        label: rust_i18n::t!("palette.board").to_string(),
        hint: None,
        command: Command::OpenBoard,
    });
    all.push(Entry {
        id: "tabs:close-all".into(),
        label: rust_i18n::t!("palette.tabs.close_all").to_string(),
        hint: None,
        command: Command::CloseAllTabs,
    });
    if can_go_back {
        all.push(Entry {
            id: "navigation:back".into(),
            label: rust_i18n::t!("palette.navigation.back").to_string(),
            hint: Some(keys("⌘[", "Ctrl+Alt+↑").into()),
            command: Command::NavigateBack,
        });
    }
    if can_go_forward {
        all.push(Entry {
            id: "navigation:forward".into(),
            label: rust_i18n::t!("palette.navigation.forward").to_string(),
            hint: Some(keys("⌘]", "Ctrl+Alt+↓").into()),
            command: Command::NavigateForward,
        });
    }
    if workspace_indexed.is_some() {
        all.push(Entry {
            id: "terminal:new".into(),
            label: rust_i18n::t!("palette.terminal.new").to_string(),
            hint: None,
            command: Command::NewTerminal,
        });
    }
    all.push(Entry {
        id: "search:everywhere".into(),
        label: rust_i18n::t!("palette.search.everywhere").to_string(),
        hint: Some(keys("⌘⇧F", "Ctrl+Shift+F").into()),
        command: Command::SearchEverywhere,
    });
    // Only where there is a workspace: its directory is what is looked in.
    if workspace_indexed.is_some() {
        all.push(Entry {
            id: "session:resume-cli".into(),
            label: rust_i18n::t!("palette.resume").to_string(),
            hint: None,
            command: Command::ResumeFromCli,
        });
    }
    all.push(Entry {
        id: "session:import-cli".into(),
        label: rust_i18n::t!("palette.import").to_string(),
        hint: None,
        command: Command::ImportFromCli,
    });
    all.push(Entry {
        id: "appearance:toggle".into(),
        label: rust_i18n::t!("palette.appearance.toggle").to_string(),
        hint: None,
        command: Command::ToggleAppearance,
    });
    all.push(Entry {
        id: "composer:attach".into(),
        label: rust_i18n::t!("palette.composer.attach").to_string(),
        hint: None,
        command: Command::AttachFiles,
    });
    all.push(Entry {
        id: "composer:stash".into(),
        label: rust_i18n::t!("palette.stash").to_string(),
        hint: None,
        command: Command::StashPrompt,
    });
    if let Some(indexed) = workspace_indexed {
        all.push(Entry {
            id: "workspace:index".into(),
            label: if indexed {
                rust_i18n::t!("palette.workspace.reindex").to_string()
            } else {
                rust_i18n::t!("palette.workspace.index").to_string()
            },
            hint: None,
            command: Command::IndexWorkspace,
        });
    }
    if session_open {
        all.push(Entry {
            id: "transcript:find".into(),
            label: rust_i18n::t!("palette.transcript.find").to_string(),
            hint: Some(keys("⌘F", "Ctrl+F").to_string()),
            command: Command::FindTranscript,
        });
        all.push(Entry {
            id: "transcript:outline".into(),
            label: rust_i18n::t!("palette.transcript.outline").to_string(),
            hint: None,
            command: Command::TogglePromptOutline,
        });
    }
    for row in rows {
        all.push(Entry {
            id: format!("workspace:{}", row.workspace.0),
            label: rust_i18n::t!("palette.switch", workspace = row.title.to_string()).to_string(),
            hint: Some(row.branch.to_string()),
            command: Command::Switch(row.workspace.clone()),
        });
    }
    all
}

/// The entries that match `query`, best first.
///
/// An empty query is the whole list, one [`Group`] after another and each in
/// the order it was built: a palette that shuffled itself before anything was
/// typed would be unreadable.
pub fn filter(mut entries: Vec<Entry>, query: &str) -> Vec<Entry> {
    let query = query.trim();
    if query.is_empty() {
        entries.sort_by_key(|entry| entry.command.group());
        return entries;
    }
    let mut matcher = Matcher::new(Config::DEFAULT);
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    // Matched against the label rather than the id: the id is ours, and the
    // label is what the reader can see themselves typing part of.
    let mut scored: Vec<(u32, Entry)> = entries
        .into_iter()
        .filter_map(|entry| {
            let mut buffer = Vec::new();
            let haystack = nucleo_matcher::Utf32Str::new(&entry.label, &mut buffer);
            pattern
                .score(haystack, &mut matcher)
                .map(|score| (score, entry.clone()))
        })
        .collect();
    // Stable on the score and then on the label, so the same query always
    // answers with the same list.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
    scored.into_iter().map(|(_, entry)| entry).collect()
}

/// The keystroke that toggles a panel, as `docs/ui.md` §6 assigns them.
fn shortcut(panel: Panel) -> &'static str {
    match panel {
        Panel::Sidebar => keys("⌘B", "Ctrl+B"),
        Panel::RightPanel => keys("⌘⌥B", "Ctrl+Alt+B"),
        Panel::TerminalDock => keys("⌘J", "Ctrl+J"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_menu_is_reachable_from_the_palette_for_the_selected_row() {
        let commands = |row: Option<&SessionRow>| -> Vec<Command> {
            row_entries(row)
                .into_iter()
                .map(|entry| entry.command)
                .collect()
        };
        assert!(commands(None).is_empty(), "nothing selected, nothing to do");

        let mut row = SessionRow::samples().remove(0);
        row.pinned = false;
        row.status.conflict = false;
        let offered = commands(Some(&row));
        assert!(offered.contains(&Command::Row(RowAction::StatusNote)));
        assert!(offered.contains(&Command::Row(RowAction::Folder)));
        assert!(offered.contains(&Command::Row(RowAction::TogglePin)));
        assert!(offered.contains(&Command::Row(RowAction::Archive)));
        assert!(!offered.contains(&Command::Row(RowAction::ResolveConflicts)));
        assert_eq!(
            offered.contains(&Command::Row(RowAction::Rename)),
            row.session.is_some()
        );

        assert_eq!(
            offered.contains(&Command::OpenInCli),
            row.session.is_some(),
            "only a conversation can be carried on elsewhere"
        );

        row.status.conflict = true;
        assert!(commands(Some(&row)).contains(&Command::Row(RowAction::ResolveConflicts)));

        row.archived = true;
        assert!(
            commands(Some(&row)).is_empty(),
            "an archived row has its own controls"
        );
    }

    #[test]
    fn the_project_menu_is_reachable_from_the_palette() {
        let commands = |place: Option<ProjectPlace>| -> Vec<Command> {
            project_entries(place)
                .into_iter()
                .map(|entry| entry.command)
                .collect()
        };
        assert!(commands(None).is_empty());

        let first = commands(Some(ProjectPlace {
            index: 0,
            count: 2,
            muted: false,
            git: true,
        }));
        assert!(first.contains(&Command::Project(ProjectAction::NewWorktree)));
        assert!(first.contains(&Command::Project(ProjectAction::Rename)));
        assert!(!first.contains(&Command::Project(ProjectAction::MoveUp)));
        assert!(first.contains(&Command::Project(ProjectAction::MoveDown)));
        assert!(first.contains(&Command::Project(ProjectAction::Mute(
            crate::notify::MuteFor::Hours(1)
        ))));
        assert!(!first.contains(&Command::Project(ProjectAction::Unmute)));

        let last_muted = commands(Some(ProjectPlace {
            index: 1,
            count: 2,
            muted: true,
            git: false,
        }));
        assert!(!last_muted.contains(&Command::Project(ProjectAction::NewWorktree)));
        assert!(last_muted.contains(&Command::Project(ProjectAction::MoveUp)));
        assert!(!last_muted.contains(&Command::Project(ProjectAction::MoveDown)));
        assert!(last_muted.contains(&Command::Project(ProjectAction::Unmute)));
        assert!(
            !last_muted
                .iter()
                .any(|command| matches!(command, Command::Project(ProjectAction::Mute(_))))
        );
    }

    #[test]
    fn saved_commands_are_offered_only_where_they_can_run() {
        use ginka_protocol::model::{QuickCommand, QuickCommandKind};
        let commands = vec![
            QuickCommand {
                id: "a".into(),
                project: None,
                name: "test".into(),
                kind: QuickCommandKind::Shell,
                body: "cargo test".into(),
            },
            QuickCommand {
                id: "b".into(),
                project: None,
                name: "Review".into(),
                kind: QuickCommandKind::Prompt,
                body: "review".into(),
            },
        ];
        assert!(quick_command_entries(&commands, false).is_empty());
        let entries = quick_command_entries(&commands, true);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].label.contains("test"));
        assert!(matches!(&entries[1].command, Command::RunQuick(command) if command.id == "b"));
    }
    use ginka_core::settings::AppSettings;

    fn layout() -> Layout {
        Layout::from_settings(&AppSettings::default())
    }

    #[test]
    fn an_open_panel_offers_to_close_and_a_closed_one_to_open() {
        // An entry that would do nothing is worse than no entry: the reader
        // has to try it to find out.
        let mut layout = layout();
        let opened = entries(&layout, &[], None, false, false, false);
        let sidebar = opened
            .iter()
            .find(|entry| entry.command == Command::TogglePanel(Panel::Sidebar))
            .unwrap();
        let before = sidebar.label.clone();

        layout.toggle(Panel::Sidebar);
        let after = entries(&layout, &[], None, false, false, false);
        let sidebar = after
            .iter()
            .find(|entry| entry.command == Command::TogglePanel(Panel::Sidebar))
            .unwrap();
        assert_ne!(before, sidebar.label);
    }

    #[test]
    fn every_surface_and_panel_is_reachable_by_typing() {
        let all = entries(&layout(), &[], None, false, false, false);
        for panel in Panel::ALL {
            assert!(
                all.iter()
                    .any(|entry| entry.command == Command::TogglePanel(*panel)),
                "{panel:?} is mouse-only without an entry"
            );
        }
        for surface in Surface::ALL {
            assert!(
                all.iter()
                    .any(|entry| entry.command == Command::ShowSurface(*surface))
            );
        }
        assert!(
            all.iter().any(|entry| entry.command == Command::OpenBoard),
            "the agents board is mouse-only without an entry"
        );
    }

    #[test]
    fn history_commands_are_offered_only_when_they_can_move() {
        let still = entries(&layout(), &[], None, false, false, false);
        assert!(!still.iter().any(|entry| matches!(
            entry.command,
            Command::NavigateBack | Command::NavigateForward
        )));

        let backwards = entries(&layout(), &[], None, false, true, false);
        assert!(
            backwards
                .iter()
                .any(|entry| entry.command == Command::NavigateBack)
        );
        assert!(
            !backwards
                .iter()
                .any(|entry| entry.command == Command::NavigateForward)
        );
    }

    #[test]
    fn typing_part_of_a_name_finds_the_entry() {
        let all = entries(&layout(), &[], None, false, false, false);
        let found = filter(all, "termi");
        assert!(
            found
                .iter()
                .take(3)
                .any(|entry| entry.command == Command::NewTerminal
                    || entry.command == Command::ShowSurface(Surface::Terminal)),
            "{:?}",
            found.iter().map(|e| &e.label).collect::<Vec<_>>()
        );
    }

    #[test]
    fn nothing_typed_is_the_whole_list_in_its_own_order() {
        let all = entries(&layout(), &[], None, false, false, false);
        assert_eq!(filter(all.clone(), "   "), all);
    }

    #[test]
    fn a_query_that_matches_nothing_answers_with_nothing() {
        let all = entries(&layout(), &[], None, false, false, false);
        assert!(filter(all, "zzzzzzzz").is_empty());
    }

    #[test]
    fn indexing_is_offered_only_for_a_workspace_and_changes_word_when_ready() {
        let without_workspace = entries(&layout(), &[], None, false, false, false);
        assert!(
            !without_workspace
                .iter()
                .any(|entry| entry.command == Command::IndexWorkspace)
        );

        let unindexed = entries(&layout(), &[], Some(false), false, false, false);
        let index = unindexed
            .iter()
            .find(|entry| entry.command == Command::IndexWorkspace)
            .unwrap();
        let indexed = entries(&layout(), &[], Some(true), false, false, false);
        let reindex = indexed
            .iter()
            .find(|entry| entry.command == Command::IndexWorkspace)
            .unwrap();
        assert_ne!(index.label, reindex.label);
    }

    #[test]
    fn session_stepping_needs_two_sessions_and_tabs_can_all_be_closed() {
        let one = vec![crate::workspace::SessionRow::samples().remove(0)];
        let many = crate::workspace::SessionRow::samples();
        let has = |entries: &[Entry], command: Command| {
            entries.iter().any(|entry| entry.command == command)
        };
        let lonely = entries(&layout(), &one, None, true, false, false);
        assert!(!has(&lonely, Command::NextSession), "nowhere to step to");
        let crowded = entries(&layout(), &many, None, true, false, false);
        assert!(has(&crowded, Command::NextSession));
        assert!(has(&crowded, Command::PreviousSession));
        assert!(has(&lonely, Command::CloseAllTabs));
    }

    #[test]
    fn conversation_search_is_offered_only_when_a_session_is_open() {
        assert!(
            !entries(&layout(), &[], None, false, false, false)
                .iter()
                .any(|entry| entry.command == Command::FindTranscript)
        );
        assert!(
            entries(&layout(), &[], None, true, false, false)
                .iter()
                .any(|entry| entry.command == Command::FindTranscript)
        );
        assert!(
            !entries(&layout(), &[], None, false, false, false)
                .iter()
                .any(|entry| entry.command == Command::TogglePromptOutline)
        );
        assert!(
            entries(&layout(), &[], None, true, false, false)
                .iter()
                .any(|entry| entry.command == Command::TogglePromptOutline)
        );
    }

    #[test]
    fn transcript_selection_is_offered_only_when_there_is_text_to_quote() {
        assert!(transcript_entries(false).is_empty());
        assert_eq!(
            transcript_entries(true)
                .into_iter()
                .map(|entry| entry.command)
                .collect::<Vec<_>>(),
            vec![Command::QuoteTranscriptSelection]
        );
    }

    #[test]
    fn an_untyped_list_keeps_each_group_in_one_run() {
        let rows = SessionRow::samples();
        let mut all = entries(&layout(), &rows, Some(false), true, true, true);
        // Added after the conversations, as the window does.
        all.extend(row_entries(rows.first()));
        all.extend(terminal_entries(TerminalActions {
            tabs: 1,
            ..Default::default()
        }));
        let count = all.len();
        let listed = filter(all, "  ");
        assert_eq!(listed.len(), count);
        let mut runs: Vec<Group> = listed.iter().map(|entry| entry.command.group()).collect();
        runs.dedup();
        assert_eq!(
            runs,
            [
                Group::Window,
                Group::Workspace,
                Group::Terminal,
                Group::Conversations
            ]
        );
    }

    #[test]
    fn searching_everywhere_is_always_offered() {
        let all = entries(&layout(), &[], None, false, false, false);
        assert_eq!(
            filter(all, "search every")
                .first()
                .map(|entry| entry.command.clone()),
            Some(Command::SearchEverywhere)
        );
    }

    #[test]
    fn resuming_a_cli_conversation_is_offered_only_in_a_workspace() {
        let offered = |indexed: Option<bool>| {
            entries(&layout(), &[], indexed, false, false, false)
                .iter()
                .any(|entry| entry.command == Command::ResumeFromCli)
        };
        assert!(offered(Some(false)));
        assert!(!offered(None));
        // The whole machine is looked through from anywhere.
        assert!(
            entries(&layout(), &[], None, false, false, false)
                .iter()
                .any(|entry| entry.command == Command::ImportFromCli)
        );
    }

    #[test]
    fn switching_between_dark_and_light_is_always_offered() {
        let all = entries(&layout(), &[], None, false, false, false);
        assert!(
            all.iter()
                .any(|entry| entry.command == Command::ToggleAppearance)
        );
        assert_eq!(
            filter(all, "dark")
                .first()
                .map(|entry| entry.command.clone()),
            Some(Command::ToggleAppearance)
        );
    }

    #[test]
    fn attaching_files_is_available_before_a_session_exists() {
        assert!(
            entries(&layout(), &[], None, false, false, false)
                .iter()
                .any(|entry| entry.command == Command::AttachFiles)
        );
    }

    #[test]
    fn a_new_terminal_is_offered_only_when_there_is_a_workspace_to_own_it() {
        let home = entries(&layout(), &[], None, false, false, false);
        assert!(
            !home
                .iter()
                .any(|entry| entry.command == Command::NewTerminal),
            "a terminal without a workspace would be a no-op"
        );

        let workspace = entries(&layout(), &[], Some(false), false, false, false);
        assert!(
            workspace
                .iter()
                .any(|entry| entry.command == Command::NewTerminal)
        );
    }

    #[test]
    fn terminal_palette_actions_follow_the_visible_terminal_state() {
        assert!(terminal_entries(TerminalActions::default()).is_empty());

        let one = terminal_entries(TerminalActions {
            tabs: 1,
            has_output: true,
            has_selection: true,
            browsing_history: true,
            ..TerminalActions::default()
        });
        for command in [
            Command::ToggleTerminalSplit,
            Command::FindTerminal,
            Command::CopyTerminalOutput,
            Command::CopyTerminalContext,
            Command::QuoteTerminalSelection,
            Command::TerminalToLive,
            Command::CloseTerminal,
        ] {
            assert!(
                one.iter().any(|entry| entry.command == command),
                "{command:?} is not reachable from the palette"
            );
        }
        assert!(!one.iter().any(|entry| matches!(
            entry.command,
            Command::FocusOtherTerminalPane | Command::NextTerminal | Command::PreviousTerminal
        )));
        let unarmed_close = one
            .iter()
            .find(|entry| entry.command == Command::CloseTerminal)
            .map(|entry| entry.label.clone())
            .unwrap();

        let split = terminal_entries(TerminalActions {
            tabs: 3,
            split: true,
            close_armed: true,
            ..TerminalActions::default()
        });
        for command in [
            Command::FocusOtherTerminalPane,
            Command::NextTerminal,
            Command::PreviousTerminal,
        ] {
            assert!(split.iter().any(|entry| entry.command == command));
        }
        let armed_close = split
            .iter()
            .find(|entry| entry.command == Command::CloseTerminal)
            .map(|entry| entry.label.clone())
            .unwrap();
        assert_ne!(
            armed_close, unarmed_close,
            "the destructive second activation must identify itself"
        );
        assert!(
            !split
                .iter()
                .any(|entry| entry.command == Command::TerminalToLive)
        );
    }

    #[test]
    fn a_blank_terminal_does_not_offer_a_no_op_copy_command() {
        let entries = terminal_entries(TerminalActions {
            tabs: 1,
            ..TerminalActions::default()
        });
        assert!(!entries.iter().any(|entry| matches!(
            entry.command,
            Command::CopyTerminalOutput
                | Command::CopyTerminalContext
                | Command::QuoteTerminalSelection
        )));
    }

    #[test]
    fn every_other_machine_can_be_opened_from_the_keyboard() {
        let names = ["gaming-pc".to_string(), "mac-studio".to_string()];
        assert_eq!(host_entries(&names, None).len(), 2);
        let from_one = host_entries(&names, Some("gaming-pc"));
        assert_eq!(from_one.len(), 1);
        assert_eq!(from_one[0].command, Command::OpenHost("mac-studio".into()));
    }
}
