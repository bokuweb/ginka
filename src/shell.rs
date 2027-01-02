//! The window shell: project/session navigation plus the conversation and
//! resizable surfaces of `docs/ui.md` §1.
//!
//! The centre column carries the transcript, the composer, the context bar and
//! the terminal dock. The transcript and composer are live: the composer starts
//! an agent in the selected workspace, or sends a follow-up to the session
//! already running there, and the transcript is folded from the daemon's event
//! stream. The terminal is still a placeholder (M3).

mod popout;
mod side_chat;

use crate::daemon::{DaemonLink, SessionLaunch};
use crate::sidebar::{SessionSidebar, SidebarEvent};
use crate::surfaces::SurfacePanel;
use ginka_core::Paths;
use ginka_core::settings::{self, AppSettings};
use ginka_protocol::event::DaemonEvent;
use ginka_protocol::model::{
    AgentStatus, Attachment, Checkpoint, EVERY_AGENT, SessionState, TranscriptEntry,
};
use ginka_protocol::provider::ProviderModel;
use ginka_protocol::{ProjectName, SessionId, SubagentStepStatus, TaskStatus, WorkspaceId};
use ginka_ui::Tokens;
use ginka_ui::chrome::{self, Tone};
use ginka_ui::home;
use ginka_ui::layout::{
    CENTRE_MIN_WIDTH, HEADER_HEIGHT, Layout, Panel, RIGHT_PANEL_RANGE, SIDEBAR_RANGE, leading_inset,
};
use ginka_ui::models::Pick;
use ginka_ui::navigation::NavigationHistory;
use ginka_ui::transcript::{
    Activity, Applied, Block as TranscriptBlock, Reveal, Transcript, head_of,
};
use ginka_ui::work::{Heading, Role};
use ginka_ui::workspace::{
    ProjectFolders, ProjectRow, SessionRow, folder_name, short_path, workspace_for_new_chat,
};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_base::{Slider, SliderIndicator, SliderThumb, SliderTrack, TextSelection};
use gpui_component::Selectable as _;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::slider::{SliderEvent, SliderState};
use gpui_component::text::TextView;
use gpui_component::tooltip::Tooltip;
use gpui_component::{
    Disableable as _, ElementExt as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState, Paste, Textarea, TextareaState},
    resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    v_flex,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

actions!(
    shell,
    [
        ToggleSidebar,
        ConversationAlone,
        PopOut,
        ToggleRightPanel,
        ToggleTerminalDock,
        TogglePalette,
        FindTranscript,
        SearchEverywhere,
        NextSurface,
        PreviousSurface,
        NextTerminalTab,
        PreviousTerminalTab,
        CopyTerminalOutput,
        NavigateBack,
        NavigateForward,
        OpenSettings,
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        NextSession,
        PreviousSession,
        CloseAllTabs,
        OpenBoard,
        StashPrompt
    ]
);

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = shell, no_json)]
struct SwitchSession(usize);

/// One place the title-bar history can revisit.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NavigationTarget {
    /// The new-chat home, optionally aimed at a registered project.
    Home(Option<ProjectName>),
    /// A workspace and its current conversation.
    Workspace(WorkspaceId),
}

/// What the composer is offering a choice of.
///
/// One at a time: two open lists over a conversation is a menu, not a
/// composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picker {
    /// Which project — or none at all — the next chat runs in.
    Project,
    /// Which local branch the current workspace has checked out.
    Branch,
    /// Which conversation in the current workspace is shown.
    Conversation,
    /// Which agent runs the next prompt.
    Agent,
    /// Configure attempts for a prompt across worktrees.
    FanOut,
    /// Which of that agent's models it runs on.
    Model,
    /// How much reasoning the selected model uses.
    ReasoningEffort,
    /// Which provider service tier the selected model uses.
    ServiceTier,
    /// Which of that agent's logins it runs on (`docs/accounts.md` §11).
    Account,
    /// What the agent may touch (`docs/roadmap.md` §3.3 N2).
    Access,
    /// Which file the `@` being typed means.
    Mention,
    /// Which command the `/` being typed means.
    Command,
    /// Which skill the `$` being typed means.
    Skill,
    /// Which pull request the `#` being typed means.
    PullRequest,
}

/// The settings page's form for a new quick command.
struct QuickForm {
    name: Entity<InputState>,
    body: Entity<InputState>,
    kind: ginka_protocol::model::QuickCommandKind,
    /// For the project on screen rather than for every project.
    project_only: bool,
    error: Option<String>,
}

/// The settings page's form for a model's price.
struct PriceForm {
    model: Entity<InputState>,
    input: Entity<InputState>,
    output: Entity<InputState>,
    error: Option<String>,
}

/// Executable override being edited for one provider.
struct ProviderProgramForm {
    provider: ginka_protocol::ProviderKind,
    path: Entity<InputState>,
    error: Option<String>,
    busy: bool,
}

/// The settings page's form for a new or existing scheduled job.
struct CronForm {
    name: Entity<InputState>,
    schedule: Entity<InputState>,
    body: Entity<InputState>,
    precheck: Entity<InputState>,
    workspace: Option<ginka_protocol::WorkspaceId>,
    /// A prompt for an agent rather than a shell command.
    chat: bool,
    editing: Option<ginka_protocol::model::CronJob>,
    error: Option<String>,
}

/// The settings page's MCP server form: what to add, and which row's
/// removal is waiting for its second click.
struct McpForm {
    name: Entity<InputState>,
    /// A URL, or a command line split the way a shell would.
    target: Entity<InputState>,
    /// What the server wants to be sent, for one with an address.
    key: Entity<InputState>,
    provider: &'static str,
    scope: ginka_protocol::model::McpScope,
    /// The `(provider, name, scope)` armed for removal.
    removing: Option<(String, String, ginka_protocol::model::McpScope)>,
    error: Option<String>,
}

const CONTEXT: &str = "Shell";

/// Apply the reader's `keymap.json` over the defaults [`init`] bound
/// (`ginka_ui::keymap`): each entry binds its keys to a named action in the
/// shell's context, or frees them with `NoAction`.
pub fn apply_keymap(cx: &mut App, overrides: &[ginka_ui::keymap::Override]) {
    let bindings: Vec<KeyBinding> = overrides
        .iter()
        .map(|entry| {
            let keys = entry.keys.as_str();
            let context = Some(CONTEXT);
            match entry.action.as_deref() {
                None => KeyBinding::new(keys, gpui::NoAction, context),
                Some("toggle_sidebar") => KeyBinding::new(keys, ToggleSidebar, context),
                Some("conversation_alone") => KeyBinding::new(keys, ConversationAlone, context),
                Some("pop_out") => KeyBinding::new(keys, PopOut, context),
                Some("toggle_right_panel") => KeyBinding::new(keys, ToggleRightPanel, context),
                Some("toggle_terminal_dock") => KeyBinding::new(keys, ToggleTerminalDock, context),
                Some("toggle_palette") => KeyBinding::new(keys, TogglePalette, context),
                Some("search_everywhere") => KeyBinding::new(keys, SearchEverywhere, context),
                Some("find_transcript") => KeyBinding::new(keys, FindTranscript, context),
                Some("next_surface") => KeyBinding::new(keys, NextSurface, context),
                Some("previous_surface") => KeyBinding::new(keys, PreviousSurface, context),
                Some("new_tab") => KeyBinding::new(keys, NewTab, context),
                Some("close_tab") => KeyBinding::new(keys, CloseTab, context),
                Some("close_all_tabs") => KeyBinding::new(keys, CloseAllTabs, context),
                Some("next_tab") => KeyBinding::new(keys, NextTab, context),
                Some("previous_tab") => KeyBinding::new(keys, PreviousTab, context),
                Some("next_session") => KeyBinding::new(keys, NextSession, context),
                Some("previous_session") => KeyBinding::new(keys, PreviousSession, context),
                Some("navigate_back") => KeyBinding::new(keys, NavigateBack, context),
                Some("navigate_forward") => KeyBinding::new(keys, NavigateForward, context),
                Some("open_settings") => KeyBinding::new(keys, OpenSettings, context),
                Some("open_board") => KeyBinding::new(keys, OpenBoard, context),
                Some("stash_prompt") => KeyBinding::new(keys, StashPrompt, Some("Composer")),
                // `ginka_ui::keymap::parse` refused anything else.
                Some(_) => KeyBinding::new(keys, gpui::NoAction, context),
            }
        })
        .collect();
    cx.bind_keys(bindings);
}

/// Bind the panel toggles.
///
/// The chords follow VS Code, because that is the muscle memory everyone using
/// this app already has.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-s", StashPrompt, Some("Composer")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-s", StashPrompt, Some("Composer")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-b", ToggleSidebar, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-b", ToggleSidebar, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-b", ToggleRightPanel, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-b", ToggleRightPanel, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-j", ToggleTerminalDock, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-j", ToggleTerminalDock, Some(CONTEXT)),
        // `docs/ui.md` §6: every action is reachable from here, so this is the
        // one chord that has to work wherever the focus happens to be.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-k", TogglePalette, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-k", TogglePalette, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-f", SearchEverywhere, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-f", SearchEverywhere, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", FindTranscript, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", FindTranscript, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-right", NextSurface, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-right", NextSurface, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-left", PreviousSurface, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-left", PreviousSurface, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-]", NextTerminalTab, Some("Terminal")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-pagedown", NextTerminalTab, Some("Terminal")),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-[", PreviousTerminalTab, Some("Terminal")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-pageup", PreviousTerminalTab, Some("Terminal")),
        KeyBinding::new(
            ginka_ui::terminal::paste_shortcut(cfg!(target_os = "macos")),
            Paste,
            Some("Terminal"),
        ),
        KeyBinding::new(
            ginka_ui::terminal::copy_shortcut(cfg!(target_os = "macos")),
            CopyTerminalOutput,
            Some("Terminal"),
        ),
        // MonoCode's tab chords. `⇧⌘[`/`⇧⌘]` are the terminal's own tabs
        // while a terminal has focus: its context is the deeper one.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-t", NewTab, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-w", CloseTab, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-]", NextTab, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-[", PreviousTab, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-t", NewTab, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-w", CloseTab, Some(CONTEXT)),
        KeyBinding::new("ctrl-tab", NextTab, Some(CONTEXT)),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some(CONTEXT)),
        // MonoCode's next/previous session, down and up the list.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-down", NextSession, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-alt-up", PreviousSession, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-shift-down", NextSession, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("alt-shift-up", PreviousSession, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-,", OpenSettings, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-,", OpenSettings, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-[", NavigateBack, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-up", NavigateBack, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-]", NavigateForward, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-alt-down", NavigateForward, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-1", SwitchSession(0), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-2", SwitchSession(1), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-3", SwitchSession(2), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-4", SwitchSession(3), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-5", SwitchSession(4), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-6", SwitchSession(5), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-7", SwitchSession(6), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-8", SwitchSession(7), Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-9", SwitchSession(8), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-1", SwitchSession(0), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-2", SwitchSession(1), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-3", SwitchSession(2), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-4", SwitchSession(3), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-5", SwitchSession(4), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-6", SwitchSession(5), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-7", SwitchSession(6), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-8", SwitchSession(7), Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-9", SwitchSession(8), Some(CONTEXT)),
    ]);
}

/// How often worktrees and their git status are re-read.
///
/// The daemon pushes what it changes, so this is the backstop rather than the
/// mechanism: it catches what happens outside the daemon — a branch switched
/// in someone's terminal, a `git worktree add` — and it is what reconnects
/// after the daemon has been restarted.
const REFRESH_INTERVAL: Duration = Duration::from_secs(15);

/// How long to wait before reaching for a daemon that was not there.
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

/// The transcript's measure, in pixels: `docs/ui.md` §3.3's ~72 characters at
/// the body size. Reading is what this column is for.
const TRANSCRIPT_MEASURE: f32 = 720.;

/// The composer card's own side padding.
const COMPOSER_INSET: f32 = 14.;

/// Where the draft's first letter falls inside the composer: the card's
/// border and padding, then the field's own. The home screen's question and
/// starters take the same inset, so all three share one left edge.
const DRAFT_INSET: f32 = COMPOSER_INSET + 11.;

/// The size conversation text is set in. A step above everything around it,
/// and in the primary colour: the answer is what the window is for, and the
/// controls are quiet so that it can be the loudest thing on the surface.
const PROSE_SIZE: f32 = 13.5;

/// The line height conversation text is set on, 1.63 of its size.
const PROSE_LINE: f32 = 22.;

/// The widest a block that carries its own side inset may be — the composer
/// and the home screen's parts — so its edges meet the conversation's.
const COLUMN_MEASURE: f32 = TRANSCRIPT_MEASURE + 32.;

/// The size a step of an agent's work is set in: under the conversation's,
/// because it is the record of the work and not what came of it.
const STEP_SIZE: f32 = 12.5;

/// The line an approval card is set on.
const ASK_LINE: f32 = 18.;

/// The line a step is set on. Said outright because a button sets its own,
/// tight enough to cut the tail off a `g`.
const STEP_LINE: f32 = 20.;

/// What a conversation's reason for waiting is about, the same on the home
/// screen and the agents board.
fn reason_tone(reason: home::Reason) -> Tone {
    match reason {
        home::Reason::Failed | home::Reason::Conflict => Tone::Failed,
        home::Reason::Asked => Tone::Attention,
        home::Reason::Review => Tone::Done,
        home::Reason::Done => Tone::Quiet,
    }
}

/// The icon a kind of step is known by, on its own line and on the line that
/// stands for a whole turn of them.
fn step_icon(kind: &str) -> Icon {
    match kind {
        "run" => Icon::new(IconName::SquareTerminal),
        "edit" => Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN),
        "search" => Icon::new(IconName::Search),
        "thinking" => Icon::new(IconName::Asterisk),
        // A standing approval that answered in the reader's place.
        ginka_ui::transcript::ALLOWED => Icon::new(IconName::Check),
        _ => Icon::empty().path(ginka_ui::assets::icon::HAMMER),
    }
}

/// The tray around something the agent asked: it says whether the reader is
/// still needed, and the caller puts the question in it.
fn asking(answered: bool, cx: &App) -> Div {
    let (label, tone, icon) = if answered {
        (
            rust_i18n::t!("question.answered"),
            Tone::Quiet,
            IconName::Check,
        )
    } else {
        (
            rust_i18n::t!("notify.needs_you"),
            Tone::Attention,
            IconName::Bell,
        )
    };
    let color = tone.color(Tokens::global(cx).colors());
    chrome::tray(cx).child(
        h_flex()
            .min_h(px(32.))
            .px(px(10.))
            .gap_2()
            .items_center()
            .text_size(px(STEP_SIZE))
            .line_height(px(STEP_LINE))
            .font_medium()
            .text_color(color)
            .child(Icon::new(icon).size(px(14.)).text_color(color))
            .child(label.to_string()),
    )
}

/// One line of an agent's work, as [`Shell::step`] draws it.
struct Step<'a> {
    /// The normalized kind, which chooses the icon and the verb.
    kind: &'a str,
    /// What it was done to.
    title: String,
    /// What came back, which the line opens to.
    output: Option<&'a str>,
    /// Whether the agent is waiting on it now.
    running: bool,
    /// Whether it reported an error.
    failed: bool,
}

/// How much of a terminal area the tab strip above the grid takes.
const TERMINAL_CHROME: f32 = 40.;

/// The size the terminal's grid is set in.
const TERMINAL_TEXT: f32 = 11.5;

/// The line height the terminal's grid is drawn at, in pixels.
const TERMINAL_LINE_HEIGHT: f32 = 15.5;

/// How many lines "Copy context" takes from a terminal: enough for a build
/// or test failure and its cause, not a whole session's log.
const TERMINAL_CONTEXT_LINES: usize = 400;

/// The hover group of one path in the terminal, which its cells share.
const TERMINAL_LINK: &str = "terminal-link";

/// The space a terminal pane keeps at its left edge, and again at its right.
const TERMINAL_PADDING: f32 = 8.;

/// How wide a terminal is told it is until the place it is drawn in has been
/// measured.
const TERMINAL_COLUMNS: u16 = 100;

/// The advance of one cell of the terminal's grid in the theme's mono font.
///
/// Measured, because the shell is told how many of them fit: a guess a tenth
/// of a pixel short puts the end of every long line past the edge.
fn terminal_cell_width(cx: &App) -> f32 {
    let text = cx.text_system();
    let font = text.resolve_font(&gpui::font(cx.theme_mono_font()));
    text.em_advance(font, px(TERMINAL_TEXT))
        .map(f32::from)
        .unwrap_or(TERMINAL_TEXT * 0.6)
}

/// The queue terminal input goes through, and the task that empties it for as
/// long as the window holds the other end.
fn terminal_input_queue(
    link: Arc<DaemonLink>,
    cx: &App,
) -> smol::channel::Sender<(ginka_protocol::TerminalId, String)> {
    let (sender, receiver) = smol::channel::unbounded();
    cx.background_spawn(async move {
        while let Ok(first) = receiver.recv().await {
            let mut waiting = vec![first];
            while let Ok(next) = receiver.try_recv() {
                waiting.push(next);
            }
            for (terminal, data) in ginka_ui::terminal::join_input(waiting) {
                link.write_terminal(&terminal, data).await;
            }
        }
    })
    .detach();
    sender
}

/// How far past the screen the transcript list lays blocks out, so a short
/// scroll does not show a block being measured.
const TRANSCRIPT_OVERDRAW: f32 = 1200.;

/// How many stored entries a conversation opens with, and how many more each
/// *Show earlier* reads: enough for the last few turns of a long session,
/// few enough that opening one does not wait on its whole history.
const TRANSCRIPT_PAGE: u32 = 400;

/// The turn-level handoff choice currently expanded in the transcript.
/// The composer's fan-out panel: how many attempts each agent gets.
struct FanOutPanel {
    /// Driver id, display name, attempts.
    counts: Vec<(String, String, usize)>,
    busy: bool,
    error: Option<String>,
}

/// The attempts of one fan-out, side by side (`docs/ui.md` §3.3).
struct Compare {
    entries: Vec<CompareEntry>,
    /// The attempt whose *Keep* was pressed once and waits for the second
    /// press, which archives the others.
    keeping: Option<ginka_protocol::WorkspaceId>,
    /// The attempt whose *Merge* was pressed once, the same way.
    merging: Option<ginka_protocol::WorkspaceId>,
    /// Set while a merge runs.
    busy: bool,
    /// Why the last merge was refused — a conflict, or uncommitted work in
    /// the project's own checkout.
    error: Option<String>,
}

/// One attempt in the comparison.
#[derive(Clone)]
struct CompareEntry {
    workspace: ginka_protocol::WorkspaceId,
    title: SharedString,
    agent: ginka_ui::workspace::Agent,
    state: ginka_ui::workspace::AgentState,
    added: u32,
    removed: u32,
    /// The attempt's last answer, once read.
    answer: Option<String>,
}

struct ForkMenu {
    turn: u32,
    seq: u64,
    busy: bool,
    error: Option<String>,
}

/// The agent's open structured questions as the reader fills them in.
struct OpenQuestionForm {
    /// The card the answers are sent against.
    card: String,
    /// What has been picked and typed.
    form: ginka_ui::question_form::QuestionForm,
    /// Each question's *Other* field.
    others: Vec<Entity<InputState>>,
    /// Where number keys land while the form has focus.
    focus: FocusHandle,
}

/// Find-in-page state for the open persisted conversation.
struct TranscriptSearch {
    query: Entity<InputState>,
    typed: String,
    matches: Vec<ginka_protocol::model::SessionMatch>,
    chosen: Option<usize>,
    loading: bool,
    error: Option<String>,
}

/// Find state for one daemon-owned terminal tab.
struct TerminalSearch {
    terminal: ginka_protocol::TerminalId,
    query: Entity<InputState>,
    matches: Vec<ginka_ui::terminal::TerminalSearchMatch>,
    chosen: Option<usize>,
}

/// A mouse selection in one visible daemon terminal.
#[derive(Clone)]
struct TerminalDrag {
    terminal: ginka_protocol::TerminalId,
    selection: ginka_ui::terminal::TerminalSelection,
}

/// One daemon-owned upload waiting in the composer, plus an optional local thumbnail.
struct ComposerAttachment {
    attachment: Attachment,
    preview: Option<Arc<gpui::Image>>,
}

/// One image being annotated before it is returned to the composer.
struct ImageMarkup {
    source_reference: Option<String>,
    source_name: String,
    preview: Arc<gpui::Image>,
    capture_size: Option<Size<Pixels>>,
    document: ginka_ui::markup::MarkupDocument,
    tool: ginka_ui::markup::MarkupTool,
    canvas_bounds: Bounds<Pixels>,
    drawing: bool,
    text: Entity<InputState>,
}

/// Upload prepared attachment bytes and build the local presentation rows.
async fn upload_attachment_payloads(
    link: Arc<DaemonLink>,
    payloads: Vec<(String, Vec<u8>)>,
) -> Result<Vec<ComposerAttachment>, String> {
    let mut uploaded = Vec::with_capacity(payloads.len());
    for (name, bytes) in payloads {
        let preview = ginka_core::files::preview_image(&bytes)
            .and_then(|image| gpui::ImageFormat::from_mime_type(&image.media_type))
            .map(|format| Arc::new(gpui::Image::from_bytes(format, bytes.clone())));
        let attachment = link.upload_attachment(name, bytes).await?;
        uploaded.push(ComposerAttachment {
            attachment,
            preview,
        });
    }
    Ok(uploaded)
}

fn paint_markup_shape(
    shape: &ginka_ui::markup::MarkupShape,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    use ginka_ui::markup::MarkupShape;
    let at = |value: ginka_ui::markup::Point| {
        point(bounds.origin.x + px(value.x), bounds.origin.y + px(value.y))
    };
    let stroke = match shape {
        MarkupShape::Highlight(_) => (px(14.), rgb(0xffd84d).alpha(0.42)),
        _ => (px(3.), rgb(0xff4d67)),
    };
    let mut builder = PathBuilder::stroke(stroke.0);
    match shape {
        MarkupShape::Pen(points) | MarkupShape::Highlight(points) => {
            for (index, value) in points.iter().enumerate() {
                if index == 0 {
                    builder.move_to(at(*value));
                } else {
                    builder.line_to(at(*value));
                }
            }
        }
        MarkupShape::Arrow([start, end]) => {
            builder.move_to(at(*start));
            builder.line_to(at(*end));
        }
        MarkupShape::Rectangle([start, end]) => {
            let left = start.x.min(end.x);
            let right = start.x.max(end.x);
            let top = start.y.min(end.y);
            let bottom = start.y.max(end.y);
            builder.move_to(at(ginka_ui::markup::Point::new(left, top)));
            builder.line_to(at(ginka_ui::markup::Point::new(right, top)));
            builder.line_to(at(ginka_ui::markup::Point::new(right, bottom)));
            builder.line_to(at(ginka_ui::markup::Point::new(left, bottom)));
            builder.close();
        }
        MarkupShape::Ellipse([start, end]) => {
            let left = start.x.min(end.x);
            let right = start.x.max(end.x);
            let top = start.y.min(end.y);
            let bottom = start.y.max(end.y);
            let radius_x = px((right - left) / 2.0);
            let radius_y = px((bottom - top) / 2.0);
            builder.move_to(at(ginka_ui::markup::Point::new(
                right,
                (top + bottom) / 2.0,
            )));
            builder.arc_to(
                point(radius_x, radius_y),
                px(0.),
                false,
                false,
                at(ginka_ui::markup::Point::new(left, (top + bottom) / 2.0)),
            );
            builder.arc_to(
                point(radius_x, radius_y),
                px(0.),
                false,
                false,
                at(ginka_ui::markup::Point::new(right, (top + bottom) / 2.0)),
            );
            builder.close();
        }
        MarkupShape::Text { at: anchor, .. } => {
            let anchor = at(*anchor);
            builder.move_to(anchor + point(px(-5.), px(0.)));
            builder.line_to(anchor + point(px(5.), px(0.)));
            builder.move_to(anchor + point(px(0.), px(-5.)));
            builder.line_to(anchor + point(px(0.), px(5.)));
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, stroke.1);
    }
}

fn markup_tool_label(tool: ginka_ui::markup::MarkupTool) -> String {
    use ginka_ui::markup::MarkupTool;
    match tool {
        MarkupTool::Pen => rust_i18n::t!("composer.markup.pen").to_string(),
        MarkupTool::Highlight => rust_i18n::t!("composer.markup.highlight").to_string(),
        MarkupTool::Arrow => rust_i18n::t!("composer.markup.arrow").to_string(),
        MarkupTool::Rectangle => rust_i18n::t!("composer.markup.rectangle").to_string(),
        MarkupTool::Ellipse => rust_i18n::t!("composer.markup.ellipse").to_string(),
        MarkupTool::Text => rust_i18n::t!("composer.markup.text").to_string(),
    }
}

pub struct Shell {
    /// What this window was opened with, for opening another.
    places: Places,
    /// The main window, when this one is a workspace's own.
    home: Option<popout::Home>,
    /// The windows this one gave a workspace to.
    popouts: Vec<popout::Popout>,
    /// Where `app.json` lives, so a toggle can be written straight back.
    paths: Paths,
    /// Whether daemon-host paths are paths on this window's machine too.
    local_paths: bool,
    settings: AppSettings,
    layout: Layout,
    /// The row the centre column is showing.
    ///
    /// `None` is the home screen: nothing registered yet, or a new chat that
    /// has not been sent. Neither is an error — the window opens on it, and
    /// the first prompt is what turns it into a conversation.
    session: Option<SessionRow>,
    /// Conversations in the selected workspace, including side questions.
    workspace_sessions: Vec<ginka_protocol::model::Session>,
    /// Every registered project, for the sidebar's headings and the
    /// composer's project chip.
    projects: Vec<ProjectRow>,
    /// Where a chat that has no workspace yet would run. `None` means no
    /// project, which is a scratch worktree rather than nowhere.
    target_project: Option<ProjectName>,
    /// Whether the agents board shows only the project on screen.
    board_one_project: bool,
    /// A project-search hit to open after the sidebar finishes switching workspaces.
    pending_file_open: Option<(WorkspaceId, String)>,
    /// A conversation to search once its workspace is on screen, from
    /// searching everywhere.
    pending_transcript_query: Option<(WorkspaceId, String)>,
    /// The conversation to show once its workspace's are listed.
    pending_conversation: Option<(WorkspaceId, SessionId)>,
    /// The transcript entry to scroll to once its conversation is on screen.
    pending_entry: Option<(SessionId, u64)>,
    /// Searching conversations and files at once, while its dialog is open.
    everywhere: Option<Everywhere>,
    /// Choosing a CLI conversation to bring in, while its dialog is open.
    resume: Option<ResumeCli>,
    /// The import dialog, while it is open.
    import: Option<ImportCli>,
    /// Everything the app knows is behind this.
    link: Arc<crate::daemon::DaemonLink>,
    /// The selected session's transcript, folded from the daemon's events.
    transcript: Transcript,
    /// Which session the transcript belongs to, so switching rows replaces it
    /// rather than appending one conversation to another.
    transcript_of: Option<SessionId>,
    /// Present while the reader is finding text in the open conversation.
    transcript_search: Option<TranscriptSearch>,
    /// The agent's open structured questions, pinned above the composer as
    /// a form until answered.
    question_form: Option<OpenQuestionForm>,
    /// Whether the turn-sized prompt navigator is expanded above the transcript.
    prompt_outline_open: bool,
    /// What each agent CLI on this machine says about itself, so the composer
    /// can say which agent it would start and whether it will work.
    agents: Vec<AgentStatus>,
    /// The panels closed to leave the conversation alone in the window.
    put_away: Vec<Panel>,
    /// Provider settings from the daemon, shown in Settings.
    provider_settings: Vec<ginka_protocol::rpc::ProviderSetting>,
    /// The MCP servers the agent CLIs are configured with, for Settings.
    mcp_servers: Vec<ginka_protocol::model::McpServerEntry>,
    /// The other machines there are, and the settings that list them.
    hosts: Entity<crate::hosts::HostsView>,
    /// The settings' list of the ACP registry's agents.
    registry: Entity<crate::registry::RegistryView>,
    /// The daemon's on/off settings the page offers, as last read.
    daemon_toggles: Vec<(&'static str, bool)>,
    /// After how many idle days the daemon archives a workspace, and the
    /// choices for it; absent until read.
    days_rules: Vec<ginka_ui::daemon_settings::DaysRule>,
    /// The last update check's answer, and whether one is on its way.
    agent_updates: Option<Vec<ginka_protocol::model::AgentUpdate>>,
    checking_updates: bool,
    /// The provider executable editor, when open in Settings.
    provider_program: Option<ProviderProgramForm>,
    /// What Settings is about to do to a login, once asked a second time.
    login_armed: Option<(LoginAction, ginka_protocol::AccountId)>,
    /// Every login of every provider, as the daemon lists them.
    accounts: Vec<ginka_protocol::model::Account>,
    /// The latest reading of each login's rate-limit windows, followed from
    /// the daemon's pushes so a chip moves when a turn moves the gauge.
    plans: Vec<ginka_protocol::model::PlanSnapshot>,
    /// How much of the answer being written is on screen.
    reveal: Reveal,
    /// The answers on screen, their file locations linked once rather than
    /// on every frame.
    /// Behind a cell because drawing a block borrows the block from here too.
    linked_answers: std::cell::RefCell<ginka_ui::transcript::LinkedAnswers>,
    /// The one re-read of the workspace list that announcements ask for.
    rows_refresh: ginka_ui::refresh::Refresh,
    /// What the daemon last said the shown session was doing.
    ///
    /// Followed from its pushes rather than from the sidebar's rows, which are
    /// only re-read on a tick: an agent that started fifteen seconds before
    /// the window admits it has started is an agent the user assumes is broken.
    session_state: Option<SessionState>,
    /// Set the moment a prompt is handed over, so the window says it is
    /// working before the daemon has had a chance to answer.
    submitted: bool,
    /// Whether the composer has the keyboard, so the card can show it.
    composer_focused: bool,
    /// Whether a press landed on a header strip and has not been released.
    ///
    /// A pending press in the window-wide header, before the drag threshold.
    header_drag: ginka_ui::layout::HeaderDrag,
    /// Which picker is open above the composer, if any.
    picker: Option<Picker>,
    /// The skills offered for the `$` being typed, if one is.
    skills: Vec<ginka_protocol::model::Skill>,
    /// The pull requests the `#` being typed may mean.
    named_pull_requests: Vec<ginka_ui::pull_request_mentions::Named>,
    /// The row of a typed-into picker that Return takes.
    picker_at: usize,
    /// Keeps that row in view.
    picker_scroll: ScrollHandle,
    /// Where the settings page is, which its index follows and moves.
    settings_scroll: ScrollHandle,
    /// The window's columns as the toolkit keeps them, and the window width
    /// and open panels they were laid out for.
    columns: Entity<ResizableState>,
    columns_for: Option<(Pixels, bool, bool)>,
    /// The section last picked from the index, until the page is scrolled by
    /// hand: the last few are too short to reach the top of it.
    settings_picked: Option<usize>,
    /// The files offered for the mention being typed, if one is.
    mentions: Vec<ginka_ui::mentions::Mention>,
    /// The commands offered for the `/` being typed, if one is.
    commands: Vec<ginka_protocol::model::SlashCommand>,
    /// Follow-ups waiting behind the selected session's active turn.
    queued_messages: Vec<ginka_protocol::model::QueuedMessage>,
    /// Whether the active transport can accept a waiting prompt immediately.
    queue_can_send_now: bool,
    /// Whether the session's queue is held (a stopped turn, a restart).
    queue_paused: bool,
    /// When a usage limit's hold on the queue lets go, in Unix seconds.
    queue_resume_at: Option<i64>,
    /// Whether this window is the one in front: a notification is for a
    /// change the reader is not already looking at.
    window_active: bool,
    /// The last state each session was seen in, so a notification is for a
    /// move out of work rather than for every reading.
    session_states: std::collections::HashMap<SessionId, SessionState>,
    /// Set by ⌘↩: the next prompt goes to the back of the queue even where
    /// the running turn could take it now — the Codex CLI's Tab.
    queue_next: bool,
    /// Stable id of the queued prompt currently being edited in the composer.
    editing_queued_message: Option<u64>,
    /// The sent prompt being edited, by transcript position: Enter runs the
    /// conversation again from it (`EditPrompt`).
    editing_prompt: Option<u64>,
    /// The ordinary draft displaced while a queued prompt is edited.
    queue_edit_draft: Option<String>,
    /// Why the most recent queue mutation was refused.
    queue_error: Option<String>,
    /// The shown workspace's open tickets: work an agent handed over, drawn
    /// as cards above the composer.
    tickets: Vec<ginka_protocol::model::Ticket>,
    /// The ticket being started, so its button cannot be pressed twice.
    ticket_busy: Option<String>,
    /// Why the most recent ticket action was refused.
    ticket_error: Option<String>,
    /// Files already copied into the daemon store for the next ordinary prompt.
    attachments: Vec<ComposerAttachment>,
    /// Full-size annotation dialog for one image attachment.
    image_markup: Option<ImageMarkup>,
    /// Whether selected files are currently being read and uploaded.
    attachment_busy: bool,
    /// Why the most recent selected file could not be attached.
    attachment_error: Option<String>,
    /// Invalidates an upload reply when navigation changed underneath it.
    attachment_generation: u64,
    /// The agent the user chose, which beats whatever would have been picked
    /// for them. `None` until they choose one.
    chosen_agent: Option<String>,
    /// The model the user chose for that agent.
    chosen_model: Option<String>,
    /// The reasoning level chosen for that model.
    chosen_reasoning_effort: Option<String>,
    /// The service tier chosen for that model.
    chosen_service_tier: Option<String>,
    /// The login the user chose for that agent. `None` runs the provider's
    /// default, which is what one login per provider always is.
    chosen_account: Option<ginka_protocol::AccountId>,
    /// The add-login dialog, while it is open.
    add_account: Option<AddAccount>,
    /// The dialog that gives a login an API key, while it is open.
    login_key: Option<LoginKey>,
    /// The add-project dialog, while it is open.
    add_project: Option<AddProject>,
    /// The setup dialog, while it is open.
    setup_dialog: Option<SetupDialog>,
    /// What the repositories of the project in the composer want done in a
    /// new worktree.
    setups: Vec<ginka_protocol::model::FolderSetup>,
    /// Set when the next prompt should open a new conversation rather than
    /// continue the one on screen.
    start_fresh: bool,
    /// The states this workspace can be put back to, one per turn.
    checkpoints: Vec<Checkpoint>,
    /// The turn whose rewind has been offered and is waiting to be confirmed.
    ///
    /// Two steps because it is destructive: work written since is removed, and
    /// a single click that quietly rewrites the worktree is not something to
    /// discover by accident.
    rewinding: Option<u32>,
    /// Completed checkpoint currently being undone through the daemon.
    undoing: Option<ginka_protocol::CheckpointId>,
    /// Last refusal, kept with its checkpoint so another turn cannot display it.
    undo_error: Option<(ginka_protocol::CheckpointId, String)>,
    /// A turn whose conversation can be continued by another agent.
    forking: Option<ForkMenu>,
    /// The fan-out panel above the composer, while it is open.
    fan_out: Option<FanOutPanel>,
    /// The fan-out comparison in the centre column, while it is open.
    comparing: Option<Compare>,
    /// Where keystrokes go when the terminal has the keyboard.
    terminal_focus: FocusHandle,
    /// Where the focus rests when nothing else has it. The window's shortcuts
    /// are bound inside the shell, so with no focus at all none would work.
    resting_focus: FocusHandle,
    /// Present while the reader is finding text in the active terminal.
    terminal_search: Option<TerminalSearch>,
    /// The visible terminal cells selected by the latest mouse drag.
    terminal_selection: Option<TerminalDrag>,
    /// Last painted bounds of each visible terminal pane.
    terminal_bounds: HashMap<ginka_protocol::TerminalId, Bounds<Pixels>>,
    /// The command palette, while it is open: what is typed into it, the
    /// entries that match, and which one Return would run.
    palette: Option<Palette>,
    /// The shells in the dock, and what each has printed.
    ///
    /// The daemon owns the ptys; these are the screens they are drawn on,
    /// which is why a window that closes and reopens finds the build still
    /// running and picks the tab back up.
    terminals: ginka_ui::terminal::TerminalTabs,
    /// The transcript, as a virtualized list (`AGENTS.md` rule 5): only the
    /// blocks near the screen are laid out, however long the conversation.
    /// One item per block, and the activity line as the last.
    transcript_list: ListState,
    /// How each block is drawn: which steps are folded away, and which block
    /// carries the line that stands for them (`ginka_ui::work`).
    work: Vec<ginka_ui::work::Place>,
    /// What the reader has opened in this conversation's work.
    work_opened: ginka_ui::work::Opened,
    /// Which transcript `work` was laid out for. Another session, or this one
    /// read from an earlier start, counts its blocks differently.
    work_of: Option<(SessionId, u64)>,
    /// `work_opened` changed since the layout was last computed.
    work_stale: bool,
    /// A block to open whatever hides it, once the layout is current.
    work_reveal: Option<usize>,
    /// Whether the transcript is still following the answer. Dropped by the
    /// reader scrolling away, restored by them coming back to the foot.
    transcript_follows: bool,
    /// Set once the window has gone back to the workspace it was left on,
    /// so a later refresh does not take the reader there again.
    selection_restored: bool,
    /// Project/session visits addressed by the title-bar arrows.
    navigation: NavigationHistory<NavigationTarget>,
    composer: Entity<TextareaState>,
    /// Search text for the model catalogue popover.
    model_query: Entity<InputState>,
    model_focus: FocusHandle,
    effort_slider: Option<(Entity<SliderState>, Subscription)>,
    /// A copied query keeps filtering in the testable `ginka-ui` layer.
    model_filter: String,
    /// The model picker shows the favorites rather than one agent's list.
    model_favorites: bool,
    /// The pointer is over a chip whose picker floats from it, so a press
    /// there is the chip's to toggle rather than a press outside the picker.
    picker_chip_hovered: bool,
    /// Search or new-branch text in the branch popover.
    branch_query: Entity<InputState>,
    /// The aside open over the conversation on screen, and its field.
    side_chat: Option<side_chat::SideChat>,
    side_input: Entity<InputState>,
    /// The session list's search field.
    sidebar_query: Entity<InputState>,
    /// A copied query keeps branch filtering in the testable `ginka-ui` layer.
    branch_filter: String,
    /// The branches most recently read from git through the daemon.
    branches: Vec<ginka_protocol::model::BranchInfo>,
    /// A branch listing or checkout refusal shown in the open popover.
    branch_error: Option<String>,
    /// Set while branch state is being read or changed.
    branch_busy: bool,
    /// Set while the daemon is opening the semantic-index terminal.
    index_starting: bool,
    /// Why the most recent indexing request could not start.
    index_error: Option<String>,
    sidebar: Entity<SessionSidebar>,
    surfaces: Entity<SurfacePanel>,
    /// The terminals are drawn in the right panel's Terminal tab rather than
    /// the dock; noted each frame.
    terminal_in_panel: bool,
    /// The right panel fills the window in place of the other columns, for
    /// reading a diff or a page at full width. Not remembered: a window that
    /// opens with its conversation hidden looks like one that lost it.
    surfaces_maximized: bool,
    /// Panels on their way in or out (`docs/ui.md` §6).
    panel_motion: ginka_ui::motion::Transitions<Panel>,
    /// A short confirmation at the foot of the window, and which one it is.
    notice: Option<(SharedString, u64)>,
    /// The size the right panel's terminal area was last laid out at.
    terminal_area: Option<(f32, f32)>,
    /// The size the terminal dock was last laid out at; `None` until it has
    /// been on screen.
    terminal_dock_area: Option<(f32, f32)>,
    /// What was typed and pasted, on its way to the daemon in that order.
    terminal_input: smol::channel::Sender<(ginka_protocol::TerminalId, String)>,
    /// The advance of one cell of the grid, as last measured.
    terminal_cell: f32,
    /// The conversations open across the top of the centre column.
    tabs: ginka_ui::tabs::Tabs,
    /// Saved commands and prompts for the project on screen (Orca's Quick
    /// Commands), read from the daemon on the refresh tick.
    quick_commands: Vec<ginka_protocol::model::QuickCommand>,
    /// Whether the terminal dock's quick-command menu is open.
    quick_menu_open: bool,
    /// The settings page's new-quick-command form.
    quick_form: QuickForm,
    price_form: PriceForm,
    /// What the user said models cost, as the settings page lists it.
    model_prices: Vec<(String, String)>,
    /// What agents may always do without asking, as Settings lists it.
    approvals: Vec<ginka_protocol::model::StandingApproval>,
    /// Which sent prompt the composer is showing, counted back from the
    /// newest, and its text: once edited, it is a draft like any other.
    recalled: Option<(usize, String)>,
    /// What the agent thinks the user might say next, and in which
    /// conversation. Shown in the composer while it is empty.
    suggested: Option<(SessionId, String)>,
    /// What the composer's placeholder was last set to.
    placeholder: String,
    /// The scheduled jobs of the project on screen.
    cron_jobs: Vec<ginka_protocol::model::CronJob>,
    /// The job whose run history is open, and its firings, newest first.
    cron_history: Option<(i64, Vec<ginka_protocol::model::CronRun>)>,
    cron_form: CronForm,
    mcp_form: McpForm,
    /// The notebook, for the Notes place (`docs/ui.md` §3.6).
    notes: Entity<crate::notes::NotesView>,
    /// The GitHub client, built the first time the Inbox is opened: it
    /// reaches for a token and the network, and a window that opened on a
    /// project has no business doing either.
    #[cfg(feature = "github")]
    inbox: Option<Entity<crate::inbox::Inbox>>,
    /// Dropping these stops the app following the system appearance and the
    /// sidebar's selection.
    _subscriptions: Vec<Subscription>,
}

/// Where a window reads and keeps things.
#[derive(Clone)]
pub struct Places {
    /// This machine's Ginka directory.
    pub home: Paths,
    /// Where this window's own view state is kept: `home`, unless the window
    /// is for another machine.
    pub view: Paths,
    /// The other machine the window is for.
    pub host: Option<ginka_client::SshHost>,
    /// The `ginka://` links the window is asked to open.
    pub links: async_channel::Receiver<String>,
}

impl Shell {
    pub fn new(
        places: Places,
        settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows: Vec<SessionRow> = Vec::new();
        let reopened = Places {
            // Links are the main window's to take.
            links: async_channel::bounded(1).1,
            ..places.clone()
        };
        let Places {
            home,
            view: paths,
            host,
            links,
        } = places;
        let host_name = host.as_ref().map(|host| host.name.clone());
        if let Some(name) = &host_name {
            // For a task switcher; the window itself says it in the sidebar.
            window.set_window_title(&format!("{name} — Ginka"));
        }
        let link = crate::daemon::DaemonLink::new(&home, host);
        let local_paths = link.allows_local_paths();
        let hosts = cx.new(|cx| crate::hosts::HostsView::new(home, host_name.clone(), window, cx));
        let registry = cx.new(|cx| crate::registry::RegistryView::new(link.clone(), window, cx));
        let registry_sign_in = cx.subscribe_in(
            &registry,
            window,
            |this, _, event: &crate::registry::SignIn, window, cx| {
                if !this.show_sign_in_dock(cx) {
                    return;
                }
                let id = event.0.clone();
                this.open_sign_in(
                    |workspace, rows, cols| ginka_protocol::Request::LoginRegistryAgent {
                        id,
                        workspace,
                        rows,
                        cols,
                    },
                    window,
                    cx,
                );
            },
        );
        sync_native_appearance(settings.appearance, cx);
        ginka_ui::math::set_drawn(settings.math);
        // The window knows the real system appearance; the App-level default
        // applied at startup was a guess made before any window existed.
        apply_theme(
            ginka_ui::Mode::resolve(settings.appearance, window.appearance()),
            cx,
        );

        // The choice is read when the system changes rather than captured now:
        // the settings page can change it while the window is open.
        cx.observe_window_activation(window, |this, window, _| {
            this.window_active = window.is_window_active();
        })
        .detach();
        let resting_focus = cx.focus_handle();
        resting_focus.focus(window, cx);
        cx.on_focus_lost(window, |this, window, cx| {
            this.resting_focus.focus(window, cx);
        })
        .detach();
        let appearance = cx.observe_window_appearance(window, |this, window, cx| {
            apply_theme(
                ginka_ui::Mode::resolve(this.settings.appearance, window.appearance()),
                cx,
            );
            window.refresh();
        });
        let notes = cx.new(|cx| crate::notes::NotesView::new(link.clone(), window, cx));
        let quick_form = QuickForm {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.quick.name").to_string())
            }),
            body: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.quick.body").to_string())
            }),
            kind: ginka_protocol::model::QuickCommandKind::Shell,
            project_only: true,
            error: None,
        };
        let price_field = |key: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = rust_i18n::t!(key).to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let price_form = PriceForm {
            model: price_field("settings.prices.model", window, cx),
            input: price_field("settings.prices.input", window, cx),
            output: price_field("settings.prices.output", window, cx),
            error: None,
        };
        let cron_form = CronForm {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.cron.name").to_string())
            }),
            schedule: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.cron.schedule").to_string())
            }),
            body: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.cron.body").to_string())
            }),
            precheck: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.cron.precheck").to_string())
            }),
            workspace: None,
            chat: false,
            editing: None,
            error: None,
        };
        let mcp_form = McpForm {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.mcp_servers.name").to_string())
            }),
            target: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("settings.mcp_servers.target").to_string())
            }),
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(rust_i18n::t!("settings.mcp_servers.key").to_string())
            }),
            provider: EVERY_AGENT,
            scope: ginka_protocol::model::McpScope::User,
            removing: None,
            error: None,
        };
        let restored_tabs = ginka_ui::tabs::Tabs::restore(
            settings
                .open_tabs
                .iter()
                .map(|id| ginka_protocol::WorkspaceId(id.clone())),
        );

        // The centre column shows whichever row the sidebar has selected; until
        // selection is wired up that is simply the first.
        let session = rows.first().cloned();
        let sidebar_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("sidebar.sessions.search").to_string())
        });
        let muted = settings.muted_projects.clone();
        let collapsed_folders = settings.collapsed_workspace_folders.clone();
        let collapsed_projects = settings.collapsed_projects.clone();
        let sidebar = cx.new(|cx| {
            let mut sidebar = SessionSidebar::new(rows, sidebar_search.clone(), host_name);
            sidebar.set_muted(muted, cx);
            sidebar.set_collapsed_folders(collapsed_folders, cx);
            sidebar.set_collapsed_projects(collapsed_projects, cx);
            sidebar
        });
        let surfaces = cx.new(|cx| SurfacePanel::new(window, cx, local_paths));

        let sidebar_search_changed =
            cx.subscribe(&sidebar_search, |this, query, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = query.read(cx).value().to_string();
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.set_search_query(value, cx));
                }
            });

        let committing = cx.subscribe_in(
            &surfaces,
            window,
            |this, _, event, window, cx| match event {
                crate::surfaces::SurfaceEvent::UsageModelsChanged => this.refresh_usage(cx),
                crate::surfaces::SurfaceEvent::RepositoryChanged => {
                    this.refresh_changes(cx);
                    let link = this.link.clone();
                    cx.spawn(async move |this, cx| {
                        pull_rows(&this, &link, cx).await.ok();
                    })
                    .detach();
                }
                crate::surfaces::SurfaceEvent::DiffContextChanged { commit, turn } => {
                    this.refresh_changes(cx);
                    if let Some(commit) = commit {
                        this.open_commit(commit.clone(), cx);
                    } else if let Some(turn) = turn {
                        this.open_turn(turn.clone(), cx);
                    }
                }
                crate::surfaces::SurfaceEvent::Arranged => {
                    this.persist_surfaces(cx);
                    this.follow_terminal_placement(cx);
                    // Not at the next refresh, which is seconds away.
                    if this.surfaces.read(cx).awaits_changes() {
                        this.refresh_changes(cx);
                    }
                    if this.surfaces.read(cx).awaits_usage() {
                        this.refresh_usage(cx);
                    }
                }
                crate::surfaces::SurfaceEvent::ToggleMaximized => {
                    let maximized = !this.surfaces_maximized;
                    this.set_surfaces_maximized(maximized, cx);
                }
                crate::surfaces::SurfaceEvent::Close => {
                    if this.layout.is_open(Panel::RightPanel) {
                        this.toggle(Panel::RightPanel, cx);
                    }
                }
                crate::surfaces::SurfaceEvent::BrowserVisited {
                    workspace,
                    url,
                    title,
                } => {
                    let (link, workspace, url, title) = (
                        this.link.clone(),
                        workspace.clone(),
                        url.clone(),
                        title.clone(),
                    );
                    cx.background_spawn(async move {
                        link.record_browser_visit(&workspace, url, title).await
                    })
                    .detach();
                }
                crate::surfaces::SurfaceEvent::BrowserTyped { workspace, query } => {
                    let (link, workspace, query) =
                        (this.link.clone(), workspace.clone(), query.clone());
                    cx.spawn(async move |this, cx| {
                        let asked = workspace.clone();
                        let pages = cx
                            .background_spawn(async move {
                                link.browser_suggestions(&asked, query).await
                            })
                            .await;
                        this.update(cx, |this, cx| {
                            this.surfaces.update(cx, |surfaces, cx| {
                                surfaces.set_browser_suggestions(&workspace, pages, cx)
                            })
                        })
                        .ok();
                    })
                    .detach();
                }
                crate::surfaces::SurfaceEvent::Commit {
                    message,
                    only_staged,
                    then,
                    amend,
                    paths,
                } => this.commit(
                    message.clone(),
                    *only_staged,
                    *then,
                    *amend,
                    paths.clone(),
                    cx,
                ),
                crate::surfaces::SurfaceEvent::Comment {
                    path,
                    line,
                    end_line,
                    text,
                } => this.leave_comment(path.clone(), *line, *end_line, text.clone(), cx),
                crate::surfaces::SurfaceEvent::SendReview => this.send_review(cx),
                crate::surfaces::SurfaceEvent::RemoveComment { id } => {
                    this.remove_comment(id.clone(), cx)
                }
                crate::surfaces::SurfaceEvent::GenerateCommitMessage {
                    generation_id,
                    only_staged,
                    paths,
                } => this.generate_commit_message(
                    generation_id.clone(),
                    *only_staged,
                    paths.clone(),
                    cx,
                ),
                crate::surfaces::SurfaceEvent::Pull => this.sync_git(RemoteAction::Pull, cx),
                crate::surfaces::SurfaceEvent::Push => this.sync_git(RemoteAction::Push, cx),
                crate::surfaces::SurfaceEvent::PushWithLease => {
                    this.sync_git(RemoteAction::PushWithLease, cx)
                }
                crate::surfaces::SurfaceEvent::LoadImageDiff {
                    path,
                    old_path,
                    source,
                } => {
                    if let Some(workspace) = this.repository_target(cx) {
                        let (link, surfaces) = (this.link.clone(), this.surfaces.clone());
                        let (path, old_path, source) =
                            (path.clone(), old_path.clone(), source.clone());
                        cx.spawn(async move |_, cx| {
                            let (asked, asked_source) = (path.clone(), source.clone());
                            let (before, after) = cx
                                .background_spawn(async move {
                                    link.image_diff(&workspace, &asked, old_path, asked_source)
                                        .await
                                })
                                .await;
                            surfaces.update(cx, |surfaces, cx| {
                                surfaces.set_image_diff(&source, path, before, after, cx)
                            });
                        })
                        .detach();
                    }
                }
                crate::surfaces::SurfaceEvent::LoadChecks => {
                    if let Some(workspace) = this.repository_target(cx) {
                        let link = this.link.clone();
                        let surfaces = this.surfaces.clone();
                        cx.spawn(async move |_, cx| {
                            let read = {
                                let workspace = workspace.clone();
                                cx.background_spawn(async move {
                                    link.pull_request_checks(&workspace).await
                                })
                                .await
                            };
                            surfaces.update(cx, |surfaces, cx| {
                                surfaces.set_checks(&workspace, read, cx)
                            });
                        })
                        .detach();
                    }
                }
                crate::surfaces::SurfaceEvent::FixChecks => {
                    if let Some(workspace) = this.repository_target(cx) {
                        let link = this.link.clone();
                        let surfaces = this.surfaces.clone();
                        cx.spawn(async move |this, cx| {
                            let sent = cx
                                .background_spawn(async move { link.fix_checks(&workspace).await })
                                .await;
                            match sent {
                                // Nothing failed, or no pull request: say so
                                // where the button was.
                                Err(error) => {
                                    surfaces.update(cx, |surfaces, cx| {
                                        surfaces.set_git_sync_result(Some(error), cx)
                                    });
                                }
                                Ok(()) => {
                                    this.update(cx, |this, cx| {
                                        this.after_row_change(async { Ok(()) }, cx)
                                    })
                                    .ok();
                                }
                            }
                        })
                        .detach();
                    }
                }
                crate::surfaces::SurfaceEvent::WatchPullRequest(watch) => {
                    if let Some(workspace) = this.session.as_ref().map(|row| row.workspace.clone())
                    {
                        let (link, watch) = (this.link.clone(), *watch);
                        this.after_row_change(
                            async move { link.watch_pull_request(&workspace, watch).await },
                            cx,
                        );
                    }
                }
                crate::surfaces::SurfaceEvent::Publish => this.publish_project(cx),
                crate::surfaces::SurfaceEvent::FixCommit { message, output } => {
                    if let Some(workspace) = this.repository_target(cx) {
                        let (link, message, output) =
                            (this.link.clone(), message.clone(), output.clone());
                        this.after_row_change(
                            async move { link.fix_commit(&workspace, message, output).await },
                            cx,
                        );
                    }
                }
                crate::surfaces::SurfaceEvent::Sync => this.sync_git(RemoteAction::Sync, cx),
                crate::surfaces::SurfaceEvent::Restack => this.restack(cx),
                crate::surfaces::SurfaceEvent::RefreshHistory => this.refresh_history(cx),
                crate::surfaces::SurfaceEvent::OpenCommit(commit) => {
                    this.open_commit(commit.clone(), cx)
                }
                crate::surfaces::SurfaceEvent::OpenTurn(checkpoint) => {
                    this.open_turn(checkpoint.clone(), cx)
                }
                crate::surfaces::SurfaceEvent::CreatePullRequest => this.create_pull_request(cx),
                crate::surfaces::SurfaceEvent::CreateGeneratedPullRequest => {
                    this.create_generated_pull_request(cx)
                }
                crate::surfaces::SurfaceEvent::Stage { path, staged } => {
                    this.stage(path.clone(), *staged, cx)
                }
                crate::surfaces::SurfaceEvent::StageHunk {
                    path,
                    header,
                    staged,
                } => this.stage_hunk(path.clone(), header.clone(), *staged, cx),
                crate::surfaces::SurfaceEvent::RevertHunk { path, header } => {
                    this.revert_hunk(path.clone(), header.clone(), cx)
                }
                crate::surfaces::SurfaceEvent::Revert { path } => this.revert(path.clone(), cx),
                crate::surfaces::SurfaceEvent::FindFiles(query) => {
                    this.find_files(query.clone(), cx)
                }
                crate::surfaces::SurfaceEvent::OpenFile(place) => {
                    this.open_file_in(place.clone(), false, window, cx)
                }
                crate::surfaces::SurfaceEvent::OpenWorkspaceFile { workspace, path } => {
                    this.open_workspace_file(workspace.clone(), path.clone(), window, cx)
                }
                crate::surfaces::SurfaceEvent::OpenDefinition { workspace, target } => {
                    this.open_definition(workspace, target.clone(), window, cx)
                }
                crate::surfaces::SurfaceEvent::OpenFileFromHistory(place) => {
                    this.open_file_in(place.clone(), true, window, cx)
                }
                crate::surfaces::SurfaceEvent::SaveFile {
                    workspace,
                    path,
                    text,
                    expected_revision,
                } => this.save_file(
                    workspace.clone(),
                    path.clone(),
                    text.clone(),
                    expected_revision.clone(),
                    cx,
                ),
                crate::surfaces::SurfaceEvent::OpenExternalEditor {
                    workspace,
                    path,
                    line,
                } => this.open_external_editor(workspace.clone(), path.clone(), *line, cx),
                crate::surfaces::SurfaceEvent::AddFileReference(reference) => {
                    this.add_file_reference(reference, window, cx)
                }
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                crate::surfaces::SurfaceEvent::AddBrowserContext(context) => {
                    this.add_browser_context(context, window, cx)
                }
                #[cfg(target_os = "macos")]
                crate::surfaces::SurfaceEvent::BrowserRepro(pane, clip, ms) => {
                    if !this.accepts_attachments() || this.image_markup.is_some() {
                        this.show_notice(
                            rust_i18n::t!("surface.browser.record_busy").to_string(),
                            cx,
                        );
                        return;
                    }
                    let pane = pane.clone();
                    let clip = clip.clone();
                    this.attach_payloads(clip.export(*ms), window, cx, move |this, window, cx| {
                        this.add_browser_context(
                            &rust_i18n::t!("surface.browser.repro_prompt"),
                            window,
                            cx,
                        );
                        let _ = pane.update(cx, |pane, cx| pane.recording_attached(&clip, cx));
                    });
                }
                #[cfg(target_os = "macos")]
                crate::surfaces::SurfaceEvent::AnnotateBrowser(image, (width, height)) => {
                    if !this.accepts_attachments() || this.image_markup.is_some() {
                        this.show_notice(
                            rust_i18n::t!("surface.browser.annotate_busy").to_string(),
                            cx,
                        );
                        return;
                    }
                    let viewport = window.viewport_size();
                    let width = (*width).max(1) as f32;
                    let height = (*height).max(1) as f32;
                    let scale = ((viewport.width.as_f32() - 48.).clamp(1., 880.) / width)
                        .min((viewport.height.as_f32() - 190.).clamp(1., 500.) / height);
                    this.start_markup(
                        None,
                        "browser".into(),
                        image.clone(),
                        Some(size(px(width * scale), px(height * scale))),
                        window,
                        cx,
                    );
                }
                crate::surfaces::SurfaceEvent::WriteTerminalSelection(selection) => {
                    this.write_terminal_selection(selection.clone(), window, cx)
                }
                crate::surfaces::SurfaceEvent::Refresh => {
                    let link = this.link.clone();
                    cx.spawn(async move |this, cx| {
                        pull_rows(&this, &link, cx).await.ok();
                    })
                    .detach();
                }
                crate::surfaces::SurfaceEvent::TerminalChosen => {
                    this.open_first_terminal(window, cx)
                }
                crate::surfaces::SurfaceEvent::RefreshSkills => this.refresh_skills(cx),
                crate::surfaces::SurfaceEvent::CreateSkill {
                    name,
                    description,
                    body,
                    project,
                } => this.create_skill(
                    name.clone(),
                    description.clone(),
                    body.clone(),
                    *project,
                    cx,
                ),
                crate::surfaces::SurfaceEvent::SetSkillEnabled { name, enabled } => {
                    this.set_skill_enabled(name.clone(), *enabled, cx)
                }
            },
        );

        let selection =
            cx.subscribe_in(
                &sidebar,
                window,
                |this, sidebar, event, window, cx| match event {
                    // The window's own way in; see `add_project`.
                    SidebarEvent::AddProjectRequested => this.open_add_project(window, cx),
                    SidebarEvent::EditProjectRequested { project } => {
                        this.open_edit_project(project, window, cx)
                    }
                    SidebarEvent::ProjectSetupRequested { project } => {
                        this.open_setup(project.clone(), None, window, cx)
                    }
                    // A new conversation in whatever is selected: the project
                    // itself, the project of the selected workspace, or none
                    // at all. The column clears and the next message opens a
                    // session rather than continuing the last one.
                    // The inbox, the notes, the settings — or a project, which
                    // the rail also announces as a selection.
                    SidebarEvent::Open(place) => this.open_place(*place, window, cx),
                    SidebarEvent::FolderVisibility {
                        project,
                        folder,
                        collapsed,
                    } => {
                        this.settings
                            .collapsed_workspace_folders
                            .set_collapsed(project, folder, *collapsed);
                        this.save_settings();
                    }
                    SidebarEvent::ProjectVisibility { project, collapsed } => {
                        if *collapsed {
                            this.settings.collapsed_projects.insert(project.0.clone());
                        } else {
                            this.settings.collapsed_projects.remove(&project.0);
                        }
                        this.save_settings();
                    }
                    SidebarEvent::PinMany {
                        project,
                        workspaces,
                        pinned,
                    } => {
                        let (link, project, workspaces, pinned) = (
                            this.link.clone(),
                            project.clone(),
                            workspaces.clone(),
                            *pinned,
                        );
                        this.after_row_change(
                            async move { link.pin_workspaces(&project, workspaces, pinned).await },
                            cx,
                        );
                    }
                    SidebarEvent::ArchiveMany {
                        project,
                        workspaces,
                        archived,
                    } => {
                        let (link, project, workspaces, archived) = (
                            this.link.clone(),
                            project.clone(),
                            workspaces.clone(),
                            *archived,
                        );
                        this.after_row_change(
                            async move {
                                link.archive_workspaces(&project, workspaces, archived)
                                    .await
                            },
                            cx,
                        );
                    }
                    SidebarEvent::Pin { workspace, pinned } => {
                        let (link, workspace, pinned) =
                            (this.link.clone(), workspace.clone(), *pinned);
                        this.after_row_change(
                            async move { link.pin_workspace(&workspace, pinned).await },
                            cx,
                        );
                    }
                    SidebarEvent::Snooze { workspace, until } => {
                        let (link, workspace, until) =
                            (this.link.clone(), workspace.clone(), *until);
                        this.after_row_change(
                            async move { link.snooze_workspace(&workspace, until).await },
                            cx,
                        );
                    }
                    SidebarEvent::Archive {
                        workspace,
                        archived,
                    } => {
                        let (link, workspace, archived) =
                            (this.link.clone(), workspace.clone(), *archived);
                        this.after_row_change(
                            async move { link.archive_workspace(&workspace, archived).await },
                            cx,
                        );
                    }
                    SidebarEvent::ResolveConflicts { workspace } => {
                        let (link, workspace) = (this.link.clone(), workspace.clone());
                        this.after_row_change(
                            async move { link.resolve_conflicts(&workspace).await },
                            cx,
                        );
                    }
                    SidebarEvent::MuteProject { project, until } => {
                        match until {
                            Some(until) => {
                                this.settings
                                    .muted_projects
                                    .insert(project.0.clone(), *until);
                            }
                            None => {
                                this.settings.muted_projects.remove(&project.0);
                            }
                        }
                        // Gone mutes are dropped as the map is written.
                        let now = chrono::Utc::now().timestamp();
                        this.settings.muted_projects.retain(|_, until| *until > now);
                        this.save_settings();
                        let muted = this.settings.muted_projects.clone();
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.set_muted(muted, cx));
                    }
                    SidebarEvent::LabelProject { project, label } => {
                        let (link, project, label) =
                            (this.link.clone(), project.clone(), label.clone());
                        this.after_row_change(
                            async move { link.set_project_label(&project, label).await },
                            cx,
                        );
                    }
                    SidebarEvent::MoveProject { project, index } => {
                        let (link, project, index) = (this.link.clone(), project.clone(), *index);
                        this.after_row_change(
                            async move { link.move_project(&project, index).await },
                            cx,
                        );
                    }
                    SidebarEvent::SetFolder { workspace, folder } => {
                        let (link, workspace, folder) =
                            (this.link.clone(), workspace.clone(), folder.clone());
                        this.after_row_change(
                            async move { link.set_workspace_folder(&workspace, folder).await },
                            cx,
                        );
                    }
                    SidebarEvent::SetFolders {
                        project,
                        workspaces,
                        folder,
                    } => {
                        let (link, project, workspaces, folder) = (
                            this.link.clone(),
                            project.clone(),
                            workspaces.clone(),
                            folder.clone(),
                        );
                        this.after_row_change(
                            async move {
                                link.set_workspace_folders(&project, workspaces, folder)
                                    .await
                            },
                            cx,
                        );
                    }
                    SidebarEvent::SetStatusNote { workspace, note } => {
                        let (link, workspace, note) =
                            (this.link.clone(), workspace.clone(), note.clone());
                        this.after_row_change(
                            async move { link.set_status_note(&workspace, note).await },
                            cx,
                        );
                    }
                    SidebarEvent::RemoveProject { project } => {
                        let (link, project) = (this.link.clone(), project.clone());
                        this.after_row_change(
                            async move { link.remove_project(&project).await },
                            cx,
                        );
                    }
                    SidebarEvent::MoveSession {
                        session,
                        from,
                        to,
                        branch,
                    } => this.move_session(
                        session.clone(),
                        from.clone(),
                        to.clone(),
                        branch.clone(),
                        cx,
                    ),
                    SidebarEvent::RemoveSession { session } => {
                        // The conversation on screen is going: drop what is
                        // drawn of it, so the refresh shows whatever the
                        // workspace holds next rather than a stale transcript.
                        if this.transcript_of.as_ref() == Some(session) {
                            this.forget_transcript();
                        }
                        let (link, session) = (this.link.clone(), session.clone());
                        this.after_row_change(
                            async move { link.remove_session(&session).await },
                            cx,
                        );
                    }
                    SidebarEvent::RemoveWorkspace { workspace } => {
                        let (link, workspace) = (this.link.clone(), workspace.clone());
                        this.after_row_change(
                            async move { link.remove_workspace(&workspace).await },
                            cx,
                        );
                    }
                    SidebarEvent::Rename { session, title } => {
                        let (link, session, title) =
                            (this.link.clone(), session.clone(), title.clone());
                        this.after_row_change(
                            async move { link.rename_session(&session, title).await },
                            cx,
                        );
                    }
                    SidebarEvent::CreateWorktree {
                        project,
                        branch,
                        on,
                    } => this.create_worktree(project.clone(), branch.clone(), on.clone(), cx),
                    SidebarEvent::ToggleAppearance => this.toggle_appearance(window, cx),
                    SidebarEvent::NewChatRequested => {
                        sidebar.update(cx, |sidebar, cx| {
                            sidebar.set_place(crate::sidebar::Place::Workspace, cx)
                        });
                        let project = sidebar.read(cx).selected_project().cloned();
                        this.start_new_chat(project, window, cx);
                    }
                    // A project was picked and nothing under it. There is no
                    // conversation to show for that, which is the point: the
                    // home screen, aimed at this project.
                    SidebarEvent::ProjectSelected => {
                        let project = sidebar.read(cx).selected_project().cloned();
                        this.start_new_chat(project, window, cx);
                    }
                    SidebarEvent::Elsewhere(workspace) => this.show_elsewhere(workspace, cx),
                    SidebarEvent::PopOut(workspace) => this.pop_out(workspace, window, cx),
                    SidebarEvent::Selected => {
                        let selected = sidebar.read(cx).selected_row().cloned();
                        let changed_workspace = this.session.as_ref().map(|row| &row.workspace)
                            != selected.as_ref().map(|row| &row.workspace);
                        if changed_workspace {
                            this.remember_workspace_view(cx);
                        }
                        this.session = selected;
                        if let Some(workspace) =
                            this.session.as_ref().map(|row| row.workspace.clone())
                        {
                            this.tabs
                                .open(ginka_ui::tabs::Tab::Workspace(workspace.clone()));
                            this.persist_tabs();
                            this.navigation
                                .visit(NavigationTarget::Workspace(workspace));
                        }
                        if changed_workspace {
                            if let Some(workspace) =
                                this.session.as_ref().map(|row| row.workspace.clone())
                            {
                                this.restore_workspace_view(&workspace, cx);
                            }
                            this.surfaces
                                .update(cx, |surfaces, cx| surfaces.clear_file(cx));
                            this.save_settings();
                        }
                        // A row says which project it is in, and the composer's
                        // chip and the next new chat both read that back.
                        this.target_project = sidebar.read(cx).selected_project().cloned();
                        // A different workspace is a different conversation.
                        this.transcript = Transcript::new();
                        this.transcript_of = None;
                        this.transcript_search = None;
                        this.session_state = None;
                        this.submitted = false;
                        this.follow_transcript();
                        this.picker = None;
                        this.attachments.clear();
                        this.image_markup = None;
                        this.surfaces
                            .update(cx, |surfaces, cx| surfaces.suspend_browser(false, cx));
                        this.attachment_busy = false;
                        this.attachment_error = None;
                        this.attachment_generation = this.attachment_generation.wrapping_add(1);
                        this.chosen_agent = None;
                        this.chosen_model = None;
                        this.chosen_reasoning_effort = None;
                        this.chosen_service_tier = None;
                        this.chosen_account = None;
                        this.start_fresh = false;
                        this.checkpoints = Vec::new();
                        this.rewinding = None;
                        this.forking = None;
                        this.index_starting = false;
                        this.index_error = None;
                        // The shells belong to the workspace, not to the
                        // window: a different workspace is a different strip.
                        this.terminal_search = None;
                        this.terminals = ginka_ui::terminal::TerminalTabs::new();
                        if this.terminal_on_screen(cx) {
                            this.adopt_terminals(cx);
                        }
                        this.mentions.clear();
                        this.queued_messages.clear();
                        this.queue_can_send_now = false;
                        this.editing_queued_message = None;
                        this.queue_edit_draft = None;
                        this.queue_error = None;
                        // Whatever was half-written here when it was last left.
                        this.composer
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.load_draft(window, cx);
                        this.refresh_queue(cx);
                        // Read now: left to the next refresh, a conversation
                        // opens empty and stays so for up to its interval.
                        let opened = this.session.as_ref().and_then(|row| row.session.clone());
                        if let Some(opened) = opened {
                            let link = this.link.clone();
                            cx.spawn(async move |this, cx| {
                                if pull_transcript(&this, &link, opened, cx).await.is_ok() {
                                    pull_rows(&this, &link, cx).await.ok();
                                }
                            })
                            .detach();
                        }
                        if changed_workspace {
                            this.tickets.clear();
                            this.ticket_error = None;
                        }
                        this.refresh_tickets(cx);
                        if this
                            .surfaces
                            .read(cx)
                            .shows(ginka_ui::surface::Surface::Skills)
                        {
                            this.refresh_skills(cx);
                        }
                        if changed_workspace
                            && this
                                .surfaces
                                .read(cx)
                                .shows(ginka_ui::surface::Surface::Files)
                        {
                            this.find_files(String::new(), cx);
                        }
                        if let Some((workspace, path)) = this.pending_file_open.take() {
                            if this.repository_root(&workspace).is_some() {
                                let place = ginka_ui::editor::FilePlace { workspace, path };
                                this.open_file_in(place, false, window, cx);
                            } else {
                                this.pending_file_open = Some((workspace, path));
                            }
                        }
                        if let Some((workspace, query)) = this.pending_transcript_query.take() {
                            if this.session.as_ref().map(|row| &row.workspace) == Some(&workspace) {
                                this.find_in_conversation(query, window, cx);
                            } else {
                                this.pending_transcript_query = Some((workspace, query));
                            }
                        }
                        cx.notify();
                    }
                },
            );

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.placeholder").to_string())
                // Grows with the prompt up to a point, then scrolls: a long
                // paste must not swallow the transcript.
                .auto_grow(1, 8)
                // Enter sends, shift-Enter is a newline -- the convention
                // every chat surface the user already has works this way.
                .submit_on_enter(true)
        });
        let model_query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.model.search").to_string())
                .submit_on_enter(true)
        });
        let model_query_changed = cx.subscribe_in(
            &model_query,
            window,
            |this, query, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.model_filter = query.read(cx).value().to_string();
                    this.highlight(0);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.take_highlighted(window, cx),
                _ => {}
            },
        );
        let branch_query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.branch.search").to_string())
                .submit_on_enter(true)
        });
        let branch_query_changed = cx.subscribe(
            &branch_query,
            |this, query, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.branch_filter = query.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { shift: false, .. } => this.take_branch_choice(cx),
                _ => {}
            },
        );
        let side_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("side_chat.placeholder").to_string())
                .submit_on_enter(true)
        });
        let side_submitted = cx.subscribe_in(
            &side_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send_to_side_chat(window, cx);
                }
            },
        );
        let submitted = cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                // ⌘↩ while an agent works: to the back of the queue, even
                // where the turn could take it now.
                InputEvent::PressEnter {
                    secondary: true,
                    shift: false,
                } if this.is_working() && this.picker.is_none() => {
                    this.queue_next = true;
                    this.submit(window, cx);
                }
                InputEvent::PressEnter { shift: false, .. } => {
                    // A mention being chosen is not a message being sent.
                    // Something being chosen is not a message being sent.
                    match this.picker {
                        Some(
                            Picker::Mention | Picker::Command | Picker::Skill | Picker::PullRequest,
                        ) => this.take_highlighted(window, cx),
                        _ => this.submit(window, cx),
                    }
                }
                InputEvent::Change => this.composer_changed(window, cx),
                InputEvent::Focus => {
                    this.composer_focused = true;
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.composer_focused = false;
                    cx.notify();
                }
                _ => {}
            },
        );

        // Worktrees change outside the app -- an agent commits, the user
        // switches a branch in a terminal, someone runs `git worktree add`. A
        // tick is how those reach the window without the user reopening it.
        // The daemon pushes those same changes as events; following the push
        // instead of polling is M2's remaining piece.
        cx.spawn({
            let link = link.clone();
            async move |this, cx| {
                // The first pass is immediate: the window is already open and
                // empty, and waiting a whole tick to fill it reads as a stall.
                let mut delay = std::time::Duration::ZERO;
                loop {
                    cx.background_executor().timer(delay).await;
                    delay = REFRESH_INTERVAL;
                    let Ok(session) = pull_rows(&this, &link, cx).await else {
                        // The window is gone; stop ticking.
                        break;
                    };
                    if let Some(session) = session
                        && pull_transcript(&this, &link, session, cx).await.is_err()
                    {
                        break;
                    }
                }
            }
        })
        .detach();

        let window_handle = window.window_handle();
        // The tick is the backstop. What makes the window feel live is the
        // daemon's own stream: an agent's text arrives as it is produced,
        // rather than up to a tick later.
        cx.spawn({
            let link = link.clone();
            async move |this, cx| {
                loop {
                    let waiting = link.clone();
                    let event = cx
                        .background_spawn(async move { waiting.next_event().await })
                        .await;
                    let Some(event) = event else {
                        // No daemon, or it stopped. Wait rather than spinning
                        // on a socket that is not there; the tick reconnects.
                        cx.background_executor().timer(RECONNECT_DELAY).await;
                        if this.upgrade().is_none() {
                            return;
                        }
                        // Another machine comes and goes; this one's daemon
                        // is started by whoever asks first.
                        if link.host().is_some() && pull_rows(&this, &link, cx).await.is_err() {
                            return;
                        }
                        continue;
                    };

                    let followed = match event.payload {
                        // A session's own output: fold in the tail if it is the
                        // one on screen, and otherwise leave it to the tick —
                        // another workspace's typing is not this column's news.
                        // The push carries the whole entry, so it goes
                        // straight in: that is what makes a prompt and the
                        // answer to it appear as they happen rather than a
                        // round trip later. A push this window cannot place —
                        // a gap, or a session it is not showing — falls back
                        // to a read.
                        DaemonEvent::SessionEvent { session, entry } => {
                            let folded = this.update(cx, |this, cx| {
                                this.side_chat_said(&session, &entry, cx);
                                this.fold_pushed(&session, entry, cx)
                            });
                            match folded {
                                Err(_) => Err(()),
                                Ok(true) => Ok(()),
                                Ok(false) => {
                                    let showing = this
                                        .update(cx, |this, _| {
                                            this.session
                                                .as_ref()
                                                .and_then(|row| row.session.clone())
                                        })
                                        .ok()
                                        .flatten();
                                    match showing {
                                        Some(showing) if showing == session => {
                                            pull_transcript(&this, &link, session, cx).await
                                        }
                                        _ => Ok(()),
                                    }
                                }
                            }
                        }
                        // What the agent is doing, as soon as it starts doing
                        // it. The sidebar's own rows follow on the next tick.
                        DaemonEvent::SessionStateChanged { session, state } => this
                            .update(cx, |this, cx| {
                                let before = this.session_states.insert(session.clone(), state);
                                this.ask_for_suggestion(&session, before, state, cx);
                                this.side_chat_state(&session, state, cx);
                                if this.settings.notifications
                                    && !this.is_popout()
                                    && !this.is_watched(cx)
                                    && let Some(notable) = ginka_ui::notify::notable(before, state)
                                {
                                    this.notify_desktop(&session, notable, cx);
                                }
                                if this.session.as_ref().and_then(|row| row.session.as_ref())
                                    == Some(&session)
                                {
                                    this.session_state = Some(state);
                                    this.submitted = false;
                                    cx.notify();
                                }
                            })
                            .map_err(|_| ()),
                        DaemonEvent::SessionQueueChanged { session } => {
                            let is_showing = this
                                .update(cx, |this, _| {
                                    this.session.as_ref().and_then(|row| row.session.as_ref())
                                        == Some(&session)
                                })
                                .unwrap_or(false);
                            if is_showing {
                                pull_queue(&this, &link, session, cx).await
                            } else {
                                Ok(())
                            }
                        }
                        // The reader has been talking to the agent in its own
                        // CLI; what was said is pushed back entry by entry.
                        DaemonEvent::CliSessionClosed { session } => {
                            let link = link.clone();
                            this.update(cx, |this, cx| {
                                // Once, whatever the number of windows.
                                if !this.is_popout() {
                                    cx.background_spawn(async move {
                                        link.sync_cli_session(&session).await
                                    })
                                    .detach();
                                }
                            })
                            .map_err(|_| ())
                        }
                        // A card came or went: re-read them if they are
                        // the shown workspace's.
                        DaemonEvent::TicketsChanged { workspace } => {
                            let is_showing = this
                                .update(cx, |this, _| {
                                    this.session.as_ref().map(|row| &row.workspace)
                                        == Some(&workspace)
                                })
                                .unwrap_or(false);
                            if is_showing {
                                pull_tickets(&this, &link, workspace, cx).await
                            } else {
                                Ok(())
                            }
                        }
                        // Anything that changes what the sidebar says.
                        DaemonEvent::ProjectsChanged
                        | DaemonEvent::WorkspacesChanged { .. }
                        | DaemonEvent::WorkspaceStatusChanged { .. }
                        | DaemonEvent::WorkspacePullRequestChanged { .. }
                        | DaemonEvent::SessionStarted { .. }
                        | DaemonEvent::SessionOptionsChanged { .. }
                        // An agent listed other models than before.
                        | DaemonEvent::AgentsChanged => this
                            .update(cx, |this, cx| this.refresh_rows(cx))
                            .map_err(|_| ()),
                        // A gauge moved. Straight onto the chip: the turn
                        // that moved it is the one the reader is watching.
                        DaemonEvent::PlanUsageChanged { snapshot } => this
                            .update(cx, |this, cx| {
                                this.plans.retain(|known| known.account != snapshot.account);
                                this.plans.push(snapshot.clone());
                                this.surfaces
                                    .update(cx, |surfaces, cx| surfaces.set_plan(snapshot, cx));
                                cx.notify();
                            })
                            .map_err(|_| ()),
                        // A login was added, removed or signed in: the list
                        // is re-read with the rest.
                        DaemonEvent::AccountsChanged => {
                            let (this, link) = (this.clone(), link.clone());
                            cx.spawn(async move |cx| {
                                if pull_rows(&this, &link, cx).await.is_err() {
                                    return;
                                }
                                this.update(cx, |this, cx| {
                                    // The daemon's active marker is
                                    // authoritative, including when another
                                    // client made the choice.
                                    this.chosen_account = None;
                                    cx.notify();
                                })
                                .ok();
                            })
                            .detach();
                            Ok(())
                        }
                        // The agent's commit message, for the box that asked
                        // for it — if it is still the workspace on screen.
                        DaemonEvent::PullRequestOpened {
                            workspace,
                            url,
                            error,
                        } => this
                            .update(cx, |this, cx| {
                                if this.repository_target(cx) == Some(workspace) {
                                    let result = url.ok_or_else(|| error.unwrap_or_default());
                                    this.surfaces.update(cx, |surfaces, cx| {
                                        surfaces.set_pull_request(result, cx)
                                    });
                                }
                            })
                            .map_err(|_| ()),
                        DaemonEvent::PromptSuggested {
                            session,
                            text,
                            error,
                        } => this
                            .update(cx, |this, cx| {
                                // An extra, so its failure is not put in
                                // front of the reader.
                                if let Some(error) = error {
                                    tracing::info!(%error, "no next prompt was suggested");
                                }
                                if this.shown_session() == Some(&session) {
                                    this.suggested = text.map(|text| (session, text));
                                    cx.notify();
                                }
                            })
                            .map_err(|_| ()),
                        DaemonEvent::AgentUpdatesChecked { updates } => this
                            .update(cx, |this, cx| {
                                this.checking_updates = false;
                                this.agent_updates = Some(updates);
                                cx.notify();
                            })
                            .map_err(|_| ()),
                        DaemonEvent::CommitMessageGenerated {
                            workspace,
                            generation_id,
                            message,
                            error,
                        } => this
                            .update(cx, |this, cx| {
                                if this.repository_target(cx) == Some(workspace) {
                                    this.surfaces.update(cx, |surfaces, cx| {
                                        surfaces.set_generated(
                                            generation_id.as_deref(),
                                            message,
                                            error,
                                            cx,
                                        )
                                    });
                                }
                            })
                            .map_err(|_| ()),
                        // The shell printed something. Straight onto its
                        // screen: a terminal that lagged behind what was typed
                        // into it would be unusable for the thing terminals
                        // are for.
                        DaemonEvent::TerminalOutput { terminal, data } => this
                            .update(cx, |this, cx| {
                                if this.terminals.feed(&terminal, &data) {
                                    // A program's own yank (OSC 52), from
                                    // live output only.
                                    if let Some(text) = this.terminals.take_clipboard(&terminal) {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    }
                                    this.refresh_terminal_search(&terminal, cx);
                                    cx.notify();
                                }
                            })
                            .map_err(|_| ()),
                        DaemonEvent::TerminalClosed { terminal } => this
                            .update(cx, |this, cx| {
                                let was_split = this.terminals.split_ids().is_some();
                                if this
                                    .terminal_search
                                    .as_ref()
                                    .is_some_and(|search| search.terminal == terminal)
                                {
                                    this.terminal_search = None;
                                }
                                this.terminals.close(&terminal);
                                if was_split && this.terminals.split_ids().is_none() {
                                    this.resize_terminal(cx);
                                }
                                this.persist();
                                cx.notify();
                            })
                            .map_err(|_| ()),
                        DaemonEvent::BrowserAsked {
                            ask,
                            workspace,
                            action,
                        } => {
                            // A browser is made in a window, so this needs it.
                            cx.update_window(window_handle, |_, window, cx| {
                                this.update(cx, |this, cx| {
                                    this.browser_asked(ask, workspace, action, window, cx)
                                })
                            })
                            .map_err(|_| ())
                            .and_then(|followed| followed.map_err(|_| ()))
                        }
                        // A chat connector came or went. Nothing in the
                        // window draws one yet; `ginka slack status` does.
                        DaemonEvent::ConnectorStateChanged { .. } => Ok(()),
                        DaemonEvent::Shutdown => {
                            cx.background_executor().timer(RECONNECT_DELAY).await;
                            Ok(())
                        }
                    };
                    if followed.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(link) = links.recv().await {
                // Where a window opens, and which agents there are, is known
                // after its first refresh.
                while this
                    .read_with(cx, |this, _| this.agents.is_empty())
                    .unwrap_or(false)
                {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(100))
                        .await;
                }
                if this
                    .update_in(cx, |this, window, cx| {
                        window.activate_window();
                        this.open_link(link, window, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        // A window that opens with the dock already open has shells waiting
        // for it: the daemon kept them running, and finding them is what makes
        // the process split visible rather than theoretical.
        cx.defer_in(window, |this, _, cx| {
            // The right panel's Terminal tab draws the same terminals as the
            // dock, so it is handed a view onto this shell once one exists.
            let shell = cx.entity();
            let host = cx.new(|cx| TerminalHost::new(&shell, cx));
            this.surfaces
                .update(cx, |surfaces, _| surfaces.set_terminal_view(host.into()));
            if this.layout.is_open(Panel::TerminalDock) {
                this.adopt_terminals(cx);
            }
            this.refresh_queue(cx);
            this.refresh_tickets(cx);
        });
        let terminal_input = terminal_input_queue(link.clone(), cx);
        cx.on_release(|this, cx| {
            this.close_popouts(cx);
            this.link.close();
        })
        .detach();
        Self {
            places: reopened,
            home: None,
            popouts: Vec::new(),
            layout: Layout::from_settings(&settings),
            link,
            transcript: Transcript::new(),
            workspace_sessions: Vec::new(),
            transcript_of: None,
            transcript_search: None,
            question_form: None,
            prompt_outline_open: false,
            agents: Vec::new(),
            put_away: Vec::new(),
            provider_settings: Vec::new(),
            mcp_servers: Vec::new(),
            daemon_toggles: Vec::new(),
            days_rules: Vec::new(),
            agent_updates: None,
            checking_updates: false,
            provider_program: None,
            login_armed: None,
            accounts: Vec::new(),
            plans: Vec::new(),
            reveal: Reveal::new(),
            linked_answers: Default::default(),
            rows_refresh: Default::default(),
            palette: None,
            terminal_focus: cx.focus_handle(),
            resting_focus,
            terminal_search: None,
            terminal_selection: None,
            terminal_bounds: HashMap::new(),
            terminals: ginka_ui::terminal::TerminalTabs::new(),
            session_state: None,
            submitted: false,
            composer_focused: false,
            header_drag: Default::default(),
            picker: None,
            skills: Vec::new(),
            named_pull_requests: Vec::new(),
            picker_at: 0,
            picker_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            columns: cx.new(|_| ResizableState::default()),
            columns_for: None,
            settings_picked: None,
            mentions: Vec::new(),
            commands: Vec::new(),
            queued_messages: Vec::new(),
            queue_can_send_now: false,
            queue_paused: false,
            queue_resume_at: None,
            window_active: true,
            session_states: std::collections::HashMap::new(),
            queue_next: false,
            editing_queued_message: None,
            editing_prompt: None,
            queue_edit_draft: None,
            queue_error: None,
            tickets: Vec::new(),
            ticket_busy: None,
            ticket_error: None,
            attachments: Vec::new(),
            image_markup: None,
            attachment_busy: false,
            attachment_error: None,
            attachment_generation: 0,
            chosen_agent: None,
            chosen_model: None,
            chosen_reasoning_effort: None,
            chosen_service_tier: None,
            chosen_account: None,
            add_account: None,
            login_key: None,
            add_project: None,
            setup_dialog: None,
            setups: Vec::new(),
            projects: Vec::new(),
            target_project: None,
            board_one_project: false,
            pending_file_open: None,
            pending_transcript_query: None,
            pending_conversation: None,
            pending_entry: None,
            everywhere: None,
            resume: None,
            import: None,
            start_fresh: false,
            checkpoints: Vec::new(),
            rewinding: None,
            undoing: None,
            undo_error: None,
            forking: None,
            fan_out: None,
            comparing: None,
            work: Vec::new(),
            work_opened: Default::default(),
            work_of: None,
            work_stale: false,
            work_reveal: None,
            transcript_list: {
                let list = ListState::new(0, ListAlignment::Top, px(TRANSCRIPT_OVERDRAW));
                list.set_follow_mode(FollowMode::Tail);
                list
            },
            transcript_follows: true,
            selection_restored: false,
            navigation: NavigationHistory::new(NavigationTarget::Home(None)),
            composer,
            model_query,
            model_focus: cx.focus_handle().tab_stop(true),
            effort_slider: None,
            model_filter: String::new(),
            model_favorites: false,
            picker_chip_hovered: false,
            branch_query,
            side_chat: None,
            side_input,
            sidebar_query: sidebar_search,
            branch_filter: String::new(),
            branches: Vec::new(),
            branch_error: None,
            branch_busy: false,
            index_starting: false,
            index_error: None,
            paths,
            local_paths,
            settings,
            session,
            sidebar,
            surfaces,
            terminal_in_panel: false,
            surfaces_maximized: false,
            panel_motion: Default::default(),
            notice: None,
            terminal_area: None,
            terminal_dock_area: None,
            terminal_input,
            terminal_cell: terminal_cell_width(cx),
            notes,
            tabs: restored_tabs,
            quick_commands: Vec::new(),
            quick_menu_open: false,
            quick_form,
            price_form,
            model_prices: Vec::new(),
            approvals: Vec::new(),
            recalled: None,
            suggested: None,
            placeholder: rust_i18n::t!("composer.placeholder").to_string(),
            cron_jobs: Vec::new(),
            cron_history: None,
            cron_form,
            mcp_form,
            hosts,
            registry,
            #[cfg(feature = "github")]
            inbox: None,
            _subscriptions: vec![
                appearance,
                registry_sign_in,
                selection,
                submitted,
                committing,
                model_query_changed,
                branch_query_changed,
                side_submitted,
                sidebar_search_changed,
            ],
        }
    }

    /// Register a repository or a folder, and aim the next chat at it.
    ///
    /// The window's own way in. The CLI remains available separately, but a
    /// reader who has just opened the app should not have to leave it to put
    /// something in it. The platform's picker names a folder on *this*
    /// machine, which is a daemon-host path only while the daemon is here
    /// (`docs/roadmap.md` §4.1); for one elsewhere the path is typed.
    fn open_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = AddProject::new(self.local_paths, window, cx);
        self.add_project = Some(dialog);
        self.project_sources_changed(window, cx);
    }

    /// The same dialog over a project that exists: its name, and the folders
    /// beside its own.
    fn open_edit_project(
        &mut self,
        project: &ProjectName,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.sidebar.read(cx).project(&project.0).cloned() else {
            return;
        };
        let mut dialog = AddProject::new(self.local_paths, window, cx);
        dialog.edit(&row);
        dialog.name.update(cx, |name, cx| {
            name.set_value(row.label.clone(), window, cx);
            name.focus(window, cx);
        });
        self.add_project = Some(dialog);
        self.project_sources_changed(window, cx);
    }

    /// Redraw the project dialog, showing in the empty name what the project
    /// would be called.
    fn project_sources_changed(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.add_project {
            let name = dialog.default_name(cx);
            dialog
                .name
                .update(cx, |field, cx| field.set_placeholder(name, window, cx));
        }
        cx.notify();
    }

    /// Ask the platform for folders while keeping the project dialog open:
    /// the project's, or the one a clone goes into.
    fn choose_project_folders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cloning) = self.add_project.as_ref().map(|dialog| dialog.cloning) else {
            return;
        };
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: !cloning,
            prompt: Some(rust_i18n::t!("project.add.folders.pick").to_string().into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            // Cancelled, or the platform refused to ask: either way there is
            // nothing to add.
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let Some(dialog) = this.add_project.as_mut() else {
                    return;
                };
                if cloning {
                    dialog.into = paths.into_iter().next();
                } else {
                    dialog.folders.add(paths);
                }
                dialog.error = None;
                this.project_sources_changed(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Pick local files and copy them into the daemon-owned attachment store.
    ///
    /// Paths never enter the transcript. Only the returned opaque references
    /// are kept by the window, so this remains valid when the daemon runs on a
    /// different host from the client.
    fn choose_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !ginka_ui::composer::can_accept_attachments(
            self.attachment_busy,
            self.session_state == Some(SessionState::AwaitingInput),
        ) {
            return;
        }
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(
                rust_i18n::t!("composer.attachment.choose")
                    .to_string()
                    .into(),
            ),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            if paths.is_empty() {
                return;
            }
            this.update(cx, |this, cx| this.attach_paths(paths, cx))
                .ok();
        })
        .detach();
    }

    /// Whether the composer can take another attachment right now.
    fn accepts_attachments(&self) -> bool {
        self.editing_queued_message.is_none()
            && ginka_ui::composer::can_accept_attachments(
                self.attachment_busy,
                self.session_state == Some(SessionState::AwaitingInput),
            )
    }

    /// Make the conversation column a target for files dragged from the OS.
    ///
    /// The whole column takes the drop rather than only the composer card, so
    /// an image let go over the transcript still lands as an attachment. An
    /// overlay names what will happen while the drag is over the column; it
    /// only paints then and never blocks the pointer otherwise.
    fn attachment_drop_target(&self, content: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        if !self.accepts_attachments() {
            return content;
        }
        let tokens = Tokens::global(cx).clone();
        div()
            .relative()
            .size_full()
            .child(content)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .opacity(0.)
                    .drag_over::<ExternalPaths>(|this, _, _, _| this.opacity(1.))
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                        this.attach_paths(paths.paths().to_vec(), cx);
                    }))
                    .p_3()
                    .child(
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .rounded(px(tokens.radius.surface))
                            .border_2()
                            .border_color(tokens.colors().accent)
                            .bg(tokens.colors().bg_surface.opacity(0.85))
                            .child(
                                Icon::empty()
                                    .path(ginka_ui::assets::icon::PAPERCLIP)
                                    .size_6()
                                    .text_color(tokens.colors().accent),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors().text_primary)
                                    .child(rust_i18n::t!("composer.attachment.drop").to_string()),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// Read local files and copy them into the daemon-owned attachment store.
    ///
    /// The picker and OS drag-and-drop converge here, so both paths get the
    /// same preview, error and stale-navigation behaviour.
    fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty()
            || !ginka_ui::composer::can_accept_attachments(
                self.attachment_busy,
                self.session_state == Some(SessionState::AwaitingInput),
            )
        {
            return;
        }
        self.attachment_busy = true;
        self.attachment_error = None;
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        let generation = self.attachment_generation;
        let link = self.link.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let uploaded = cx
                .background_spawn(async move {
                    let mut payloads = Vec::with_capacity(paths.len());
                    for path in paths {
                        let metadata = std::fs::metadata(&path)
                            .map_err(|error| format!("{}: {error}", path.display()))?;
                        if !metadata.is_file() {
                            return Err(format!("{}: not a file", path.display()));
                        }
                        let bytes = std::fs::read(&path)
                            .map_err(|error| format!("{}: {error}", path.display()))?;
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        payloads.push((name, bytes));
                    }
                    upload_attachment_payloads(link, payloads).await
                })
                .await;
            this.update(cx, |this, cx| {
                if this.attachment_generation != generation {
                    return;
                }
                this.attachment_busy = false;
                match uploaded {
                    Ok(uploaded) => this.attachments.extend(uploaded),
                    Err(error) => this.attachment_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Upload image bytes found on the system clipboard.
    ///
    /// This observes the same Paste action as the text area. Text-only paste
    /// remains entirely owned by the input, while image entries become
    /// ordinary daemon attachments.
    fn paste_attachments(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if !ginka_ui::composer::can_accept_attachments(
            self.attachment_busy,
            self.session_state == Some(SessionState::AwaitingInput),
        ) {
            return;
        }
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        let first_ordinal = self.attachments.len() + 1;
        let payloads = clipboard
            .entries
            .into_iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::Image(image) if !image.bytes.is_empty() => {
                    Some((image.format.extension().to_string(), image.bytes))
                }
                _ => None,
            })
            .enumerate()
            .map(|(index, (extension, bytes))| {
                (
                    ginka_ui::composer::pasted_image_name(first_ordinal + index, &extension),
                    bytes,
                )
            })
            .collect::<Vec<_>>();
        self.attach_payloads(payloads, window, cx, |_, _, _| {});
    }

    fn attach_payloads(
        &mut self,
        payloads: Vec<(String, Vec<u8>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_success: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if payloads.is_empty() {
            return;
        }

        self.attachment_busy = true;
        self.attachment_error = None;
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        let generation = self.attachment_generation;
        let link = self.link.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let uploaded = cx
                .background_spawn(async move { upload_attachment_payloads(link, payloads).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.attachment_generation != generation {
                    return;
                }
                this.attachment_busy = false;
                match uploaded {
                    Ok(uploaded) => {
                        this.attachments.extend(uploaded);
                        on_success(this, window, cx);
                    }
                    Err(error) => this.attachment_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Remove one uploaded file from the next prompt.
    ///
    /// Its daemon blob is deliberately left for ordinary store cleanup: a
    /// client must not delete content another draft may already reference.
    fn remove_attachment(&mut self, reference: &str, cx: &mut Context<Self>) {
        self.attachments
            .retain(|attachment| attachment.attachment.reference != reference);
        self.attachment_error = None;
        cx.notify();
    }

    /// Open the non-destructive annotation dialog for an uploaded image.
    fn open_image_markup(&mut self, reference: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(attachment) = self
            .attachments
            .iter()
            .find(|a| a.attachment.reference == reference)
        else {
            return;
        };
        let Some(preview) = attachment.preview.clone() else {
            return;
        };
        self.start_markup(
            Some(reference.to_string()),
            attachment.attachment.name.clone(),
            preview,
            None,
            window,
            cx,
        );
    }

    fn start_markup(
        &mut self,
        source_reference: Option<String>,
        source_name: String,
        preview: Arc<gpui::Image>,
        capture_size: Option<Size<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.attachment_error = None;
        let text = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.markup.text_placeholder").to_string())
        });
        self.image_markup = Some(ImageMarkup {
            source_reference,
            source_name,
            preview,
            capture_size,
            document: ginka_ui::markup::MarkupDocument::default(),
            tool: ginka_ui::markup::MarkupTool::Pen,
            canvas_bounds: Bounds::default(),
            drawing: false,
            text,
        });
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.suspend_browser(true, cx));
        cx.notify();
    }

    fn markup_point(bounds: Bounds<Pixels>, position: Point<Pixels>) -> ginka_ui::markup::Point {
        ginka_ui::markup::Point::new(
            (position.x - bounds.origin.x)
                .as_f32()
                .clamp(0.0, bounds.size.width.as_f32()),
            (position.y - bounds.origin.y)
                .as_f32()
                .clamp(0.0, bounds.size.height.as_f32()),
        )
    }

    fn begin_markup(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(markup) = self.image_markup.as_mut() else {
            return;
        };
        let at = Self::markup_point(markup.canvas_bounds, event.position);
        if markup.tool == ginka_ui::markup::MarkupTool::Text {
            let text = markup.text.read(cx).value().to_string();
            markup.document.commit_text(at, text);
        } else {
            markup.document.begin(markup.tool, at);
            markup.drawing = true;
        }
        cx.notify();
    }

    fn extend_markup(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(markup) = self.image_markup.as_mut() else {
            return;
        };
        if !markup.drawing {
            return;
        }
        markup
            .document
            .extend(Self::markup_point(markup.canvas_bounds, event.position));
        cx.notify();
    }

    fn finish_markup(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(markup) = self.image_markup.as_mut() else {
            return;
        };
        if markup.drawing {
            markup
                .document
                .finish(Self::markup_point(markup.canvas_bounds, event.position));
            markup.drawing = false;
            cx.notify();
        }
    }

    /// Upload the flattened annotation through the same daemon path as every
    /// other attachment, replacing the unmarked source in this draft.
    fn submit_image_markup(&mut self, cx: &mut Context<Self>) {
        let Some(markup) = self.image_markup.as_ref() else {
            return;
        };
        if self.attachment_busy || markup.document.shapes().is_empty() {
            return;
        }
        let preview = markup.preview.clone();
        let dimensions = markup.canvas_bounds.size;
        let document = markup.document.clone();
        let source_reference = markup.source_reference.clone();
        let name = format!("annotated-{}.svg", markup.source_name);
        #[cfg(target_os = "macos")]
        let browser = source_reference.is_none();
        let link = self.link.clone();
        let generation = self.attachment_generation;
        self.attachment_busy = true;
        self.attachment_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let uploaded = cx
                .background_spawn(async move {
                    use base64::Engine as _;
                    let url = format!(
                        "data:{};base64,{}",
                        preview.format.mime_type(),
                        base64::engine::general_purpose::STANDARD.encode(&preview.bytes)
                    );
                    let svg = ginka_ui::markup::compose_svg(
                        &url,
                        dimensions.width.as_f32(),
                        dimensions.height.as_f32(),
                        &document,
                    )
                    .ok_or_else(|| rust_i18n::t!("surface.browser.capture_failed").to_string())?;
                    #[cfg(target_os = "macos")]
                    let payload = if browser {
                        (
                            "annotated-browser.png".to_owned(),
                            crate::annotation::png(&svg)?,
                        )
                    } else {
                        (name, svg.into_bytes())
                    };
                    #[cfg(not(target_os = "macos"))]
                    let payload = (name, svg.into_bytes());
                    upload_attachment_payloads(link, vec![payload]).await
                })
                .await;
            this.update(cx, |this, cx| {
                if this.attachment_generation != generation {
                    return;
                }
                this.attachment_busy = false;
                match uploaded {
                    Ok(uploaded) => {
                        this.attachments.retain(|attachment| {
                            Some(&attachment.attachment.reference) != source_reference.as_ref()
                        });
                        this.attachments.extend(uploaded);
                        this.image_markup = None;
                        this.surfaces
                            .update(cx, |surfaces, cx| surfaces.suspend_browser(false, cx));
                    }
                    Err(error) => this.attachment_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Do what the project dialog says: register, clone or change a project.
    fn submit_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.add_project.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        if dialog.cloning {
            let url = dialog.url.read(cx).value().trim().to_string();
            if url.is_empty() {
                dialog.error = Some(rust_i18n::t!("project.add.url.required").to_string());
                cx.notify();
                return;
            }
            return self.submit_clone(url, window, cx);
        }
        // Typed and submitted at once, as one folder usually is.
        dialog.add_typed(window, cx);
        let Some(main) = dialog.folders.main().cloned() else {
            dialog.error = Some(rust_i18n::t!("project.add.source.required").to_string());
            cx.notify();
            return;
        };
        let typed = dialog.name.read(cx).value().trim().to_string();
        let editing = dialog.editing.clone();
        let (add, remove) = dialog
            .folders
            .changes(editing.as_ref().map_or(&[], |row| row.folders.as_slice()));
        dialog.busy = true;
        dialog.error = None;
        cx.notify();

        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx
                .background_spawn(async move {
                    let Some(row) = editing else {
                        let label = if typed.is_empty() {
                            folder_name(&main)
                        } else {
                            typed
                        };
                        let name = link.add_project(main, Some(label)).await?.name;
                        let refused = match add.is_empty() {
                            true => None,
                            false => link
                                .edit_project_folders(&name, add, remove)
                                .await
                                .err()
                                .map(|error| {
                                    rust_i18n::t!("project.add.folders.unadded", error = error)
                                        .to_string()
                                }),
                        };
                        return Ok((Some(name), refused));
                    };
                    if !add.is_empty() || !remove.is_empty() {
                        link.edit_project_folders(&row.name, add, remove).await?;
                    }
                    if typed != row.label.as_ref() {
                        link.set_project_label(&row.name, typed).await?;
                    }
                    Ok((None, None))
                })
                .await;
            this.update_in(cx, |this, window, cx| match done {
                Ok((made, refused)) => {
                    this.add_project = None;
                    if let Some(project) = made {
                        this.start_new_chat(Some(project), window, cx);
                    }
                    if let Some(refused) = refused {
                        this.show_notice(refused, cx);
                    }
                    cx.notify();
                }
                Err(error) => {
                    if let Some(dialog) = this.add_project.as_mut() {
                        dialog.busy = false;
                        dialog.error = Some(error);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Clone what the dialog names, into the folder it chose or Ginka's own.
    fn submit_clone(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.add_project.as_mut() else {
            return;
        };
        let into = match (
            dialog.into.clone(),
            ginka_core::clone::folder_for(&url).map_err(|error| error.to_string()),
        ) {
            (_, Err(error)) => {
                dialog.error = Some(error);
                cx.notify();
                return;
            }
            (folder, Ok(name)) => folder.map(|folder| folder.join(name)),
        };
        let label =
            Some(dialog.name.read(cx).value().trim().to_string()).filter(|label| !label.is_empty());
        dialog.busy = true;
        dialog.error = None;
        cx.notify();

        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let cloned = cx
                .background_spawn(async move { link.clone_project(url, into, label).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                // Closed while it was cloning: the project is in the list,
                // and the reader is left where they went.
                let Some(dialog) = this.add_project.as_mut() else {
                    if let Err(error) = cloned {
                        this.show_notice(error, cx);
                    }
                    return;
                };
                match cloned {
                    Ok(project) => {
                        this.add_project = None;
                        this.start_new_chat(Some(project.name), window, cx);
                    }
                    Err(error) => {
                        dialog.busy = false;
                        dialog.error = Some(error);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Clear the column for a new conversation, aimed at `project`.
    ///
    /// A chat is started before it has a workspace: the reader picks a project
    /// (or none), says what they want, and only then is there a worktree and a
    /// session to show. Everything a conversation carries — its transcript,
    /// its checkpoints, its shells — belongs to the one being left, so all of
    /// it goes.
    fn start_new_chat(
        &mut self,
        project: Option<ProjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = project.clone();
        if self.in_main_window(true, cx, move |main, window, cx| {
            main.start_new_chat(asked, window, cx)
        }) {
            return;
        }
        self.navigation
            .visit(NavigationTarget::Home(project.clone()));
        self.tabs.open(ginka_ui::tabs::Tab::New);
        self.remember_workspace_view(cx);
        self.save_settings();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.aim_at(project.clone(), cx));
        self.target_project = project;
        self.session = None;
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.clear_file(cx));
        self.transcript = Transcript::new();
        self.transcript_of = None;
        self.transcript_search = None;
        self.session_state = None;
        self.submitted = false;
        self.follow_transcript();
        // The next prompt opens a session rather than continuing whichever one
        // the workspace it lands in happens to hold: that is what "new" said.
        self.start_fresh = true;
        self.picker = None;
        self.mentions.clear();
        self.commands.clear();
        self.queued_messages.clear();
        self.queue_can_send_now = false;
        self.editing_queued_message = None;
        self.queue_edit_draft = None;
        self.queue_error = None;
        self.tickets.clear();
        self.ticket_error = None;
        self.attachments.clear();
        self.image_markup = None;
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.suspend_browser(false, cx));
        self.attachment_busy = false;
        self.attachment_error = None;
        self.attachment_generation = self.attachment_generation.wrapping_add(1);
        self.checkpoints = Vec::new();
        self.rewinding = None;
        self.forking = None;
        self.index_starting = false;
        self.index_error = None;
        // The shells belong to the workspace that is no longer on screen.
        self.terminal_search = None;
        self.terminals = ginka_ui::terminal::TerminalTabs::new();
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.composer.focus_handle(cx).focus(window, cx);
        if self
            .surfaces
            .read(cx)
            .shows(ginka_ui::surface::Surface::Skills)
        {
            self.refresh_skills(cx);
        }
        cx.notify();
    }

    /// Show a workspace this window has just decided on.
    ///
    /// Before any refresh has listed it, which is why the row is passed in
    /// rather than looked up: a scratch worktree made half a second ago is
    /// where the prompt is about to go, and waiting a tick to admit it exists
    /// would leave the reader watching an empty window.
    fn adopt(&mut self, row: SessionRow, cx: &mut Context<Self>) {
        self.reclaim(&row.workspace, cx);
        let changed_workspace =
            self.session.as_ref().map(|current| &current.workspace) != Some(&row.workspace);
        if changed_workspace {
            self.remember_workspace_view(cx);
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.adopt_workspace(row.workspace.clone(), cx)
        });
        self.target_project = Some(ProjectName(row.origin.to_string()));
        self.navigation
            .visit(NavigationTarget::Workspace(row.workspace.clone()));
        // A new chat's tab becomes its conversation in place.
        self.tabs.promote_new(row.workspace.clone());
        self.persist_tabs();
        self.session = Some(row);
        if changed_workspace {
            let workspace = self
                .session
                .as_ref()
                .expect("a workspace was just adopted")
                .workspace
                .clone();
            self.restore_workspace_view(&workspace, cx);
            self.surfaces
                .update(cx, |surfaces, cx| surfaces.clear_file(cx));
            self.load_restored_surfaces(cx);
            self.save_settings();
        }
        cx.notify();
    }

    /// Read the saved commands for the project on screen.
    fn refresh_quick_commands(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let project = self.target_project.clone();
        cx.spawn(async move |this, cx| {
            let commands = cx
                .background_spawn(async move { link.quick_commands(project).await })
                .await;
            this.update(cx, |this, cx| {
                if this.quick_commands != commands {
                    this.quick_commands = commands;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn refresh_setups(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.target_project.clone() else {
            self.setups.clear();
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = project.clone();
            let found = cx
                .background_spawn(async move { link.project_setup(&asked).await })
                .await
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                if this.target_project.as_ref() == Some(&project) && this.setups != found {
                    this.setups = found;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Open what a project wants done in a new worktree, at `folder` if it is
    /// one of its repositories.
    fn open_setup(
        &mut self,
        project: ProjectName,
        folder: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let asked = project.clone();
            let found = cx
                .background_spawn(async move { link.project_setup(&asked).await })
                .await;
            this.update_in(cx, |this, window, cx| match found {
                Ok(setups) if !setups.is_empty() => {
                    let dialog = SetupDialog::new(project, setups, folder, window, cx);
                    dialog.focus(window, cx);
                    this.setup_dialog = Some(dialog);
                    cx.notify();
                }
                Ok(_) => {}
                Err(error) => this.show_notice(error, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Save or allow the setup on show. Another repository's that still asks
    /// for an answer comes next; only what was on show is ever allowed.
    fn submit_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.setup_dialog.as_mut().filter(|dialog| !dialog.busy) else {
            return;
        };
        let form = &dialog.forms[dialog.at];
        let (project, folder) = (dialog.project.clone(), form.shown.folder.clone());
        let request = match form.submit(cx) {
            ginka_ui::setup::Submit::Nothing => return,
            ginka_ui::setup::Submit::Allow => ginka_protocol::Request::AllowSetup {
                project,
                folder,
                commands: form.shown.commands.clone(),
            },
            ginka_ui::setup::Submit::Save => ginka_protocol::Request::SaveSetup {
                project,
                folder,
                copy: ginka_ui::setup::lines(&form.copy.read(cx).value()),
                commands: ginka_ui::setup::lines(&form.commands.read(cx).value()),
            },
        };
        dialog.busy = true;
        dialog.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let answer = cx
                .background_spawn(async move { link.setups(request).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.refresh_setups(cx);
                cx.notify();
                let Some(dialog) = this.setup_dialog.as_mut() else {
                    return;
                };
                dialog.busy = false;
                match answer {
                    Ok(setups) => {
                        let at = dialog.at;
                        if let Some(now) = setups
                            .into_iter()
                            .find(|setup| setup.folder == dialog.forms[at].shown.folder)
                        {
                            dialog.forms[at].shown = now;
                        }
                        let next = dialog
                            .forms
                            .iter()
                            .position(|form| form.submit(cx) != ginka_ui::setup::Submit::Nothing);
                        match next {
                            Some(next) => {
                                dialog.at = next;
                                dialog.focus(window, cx);
                            }
                            None => this.setup_dialog = None,
                        }
                    }
                    Err(error) => dialog.error = Some(error),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Leave the workspace on screen without its setup.
    fn skip_setup(&mut self, workspace: WorkspaceId, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.skip_setup(workspace).await })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.show_notice(error, cx);
                }
                this.refresh_setups(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Run a saved command: a shell one in a new terminal in the dock, a
    /// prompt sent to the conversation on screen.
    fn run_quick(
        &mut self,
        command: ginka_protocol::model::QuickCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.quick_menu_open = false;
        match command.kind {
            ginka_protocol::model::QuickCommandKind::Prompt => {
                self.composer
                    .update(cx, |state, cx| state.set_value(command.body, window, cx));
                self.submit(window, cx);
            }
            ginka_protocol::model::QuickCommandKind::Shell => {
                let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
                    return;
                };
                self.bring_terminals_on_screen(cx);
                let (rows, cols) = self.dock_size();
                let link = self.link.clone();
                let title = command.name.clone();
                cx.spawn(async move |this, cx| {
                    let opened = cx
                        .background_spawn(async move {
                            link.run_quick_command(&workspace, command.id, rows, cols)
                                .await
                        })
                        .await;
                    this.update(cx, |this, cx| {
                        match opened {
                            Ok(terminal) => {
                                this.terminals.open(terminal, title, rows, cols);
                                this.resize_terminal(cx);
                                this.persist();
                                this.adopt_terminals(cx);
                            }
                            Err(error) => tracing::warn!(%error, "a quick command did not run"),
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// The dock's quick-command menu: the project's shell commands, each a
    /// button that runs it in a new terminal.
    fn quick_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.quick_menu_open {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let commands: Vec<_> = self
            .quick_commands
            .iter()
            .filter(|command| command.kind == ginka_protocol::model::QuickCommandKind::Shell)
            .cloned()
            .collect();
        Some(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_1()
                .flex_wrap()
                .border_b_1()
                .border_color(tokens.colors().border_subtle)
                .children(commands.into_iter().map(|command| {
                    let label = command.name.clone();
                    let tooltip = command.body.clone();
                    Button::new(SharedString::from(format!("quick-run-{}", command.id)))
                        .ghost()
                        .compact()
                        .tooltip(tooltip)
                        .label(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_quick(command.clone(), window, cx)
                        }))
                }))
                .into_any_element(),
        )
    }

    /// Read the scheduled jobs for the project on screen.
    fn refresh_cron_jobs(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let project = self.target_project.clone();
        cx.spawn(async move |this, cx| {
            let jobs = cx
                .background_spawn(async move { link.cron_jobs(project).await })
                .await;
            this.update(cx, |this, cx| {
                if this.cron_jobs != jobs {
                    this.cron_jobs = jobs;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Send one change to the scheduled jobs, then read them again.
    fn cron_request(
        &mut self,
        work: impl std::future::Future<Output = Result<(), String>> + Send + 'static,
        clear_form: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_spawn(work).await;
            this.update_in(cx, |this, window, cx| {
                match done {
                    Ok(()) => {
                        this.cron_form.error = None;
                        if clear_form {
                            this.cron_form.editing = None;
                            this.cron_form.workspace = None;
                            for input in [
                                this.cron_form.name.clone(),
                                this.cron_form.schedule.clone(),
                                this.cron_form.body.clone(),
                                this.cron_form.precheck.clone(),
                            ] {
                                input.update(cx, |state, cx| state.set_value("", window, cx));
                            }
                        }
                    }
                    Err(error) => this.cron_form.error = Some(error),
                }
                this.refresh_cron_jobs(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Open a job's run history under its row, or close it if it is open.
    fn toggle_cron_history(&mut self, id: i64, cx: &mut Context<Self>) {
        if self
            .cron_history
            .as_ref()
            .is_some_and(|(open, _)| *open == id)
        {
            self.cron_history = None;
            cx.notify();
            return;
        }
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let runs = cx
                .background_spawn(async move {
                    link.cron_runs(id, ginka_ui::scheduled::HISTORY_LIMIT).await
                })
                .await;
            this.update(cx, |this, cx| {
                this.cron_history = Some((id, runs));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Fill the settings form from a job in the selected project.
    fn edit_cron_job(
        &mut self,
        job: ginka_protocol::model::CronJob,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, value) in [
            (self.cron_form.name.clone(), job.name.clone()),
            (self.cron_form.schedule.clone(), job.schedule.clone()),
            (self.cron_form.body.clone(), job.body.clone()),
            (
                self.cron_form.precheck.clone(),
                job.precheck.clone().unwrap_or_default(),
            ),
        ] {
            input.update(cx, |state, cx| state.set_value(&value, window, cx));
        }
        self.cron_form.workspace = job.workspace.clone();
        self.cron_form.chat = job.via == ginka_protocol::model::CronVia::Chat;
        self.cron_form.editing = Some(job);
        self.cron_form.error = None;
        cx.notify();
    }

    /// Leave edit mode and reset the form for a new job.
    fn cancel_cron_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cron_form.editing = None;
        self.cron_form.workspace = None;
        self.cron_form.error = None;
        for input in [
            self.cron_form.name.clone(),
            self.cron_form.schedule.clone(),
            self.cron_form.body.clone(),
            self.cron_form.precheck.clone(),
        ] {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Save the settings page's scheduled job in the project on screen.
    fn save_cron_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.target_project.clone() else {
            self.cron_form.error = Some(rust_i18n::t!("settings.cron.needs_project").to_string());
            cx.notify();
            return;
        };
        if self
            .cron_form
            .editing
            .as_ref()
            .is_some_and(|job| job.project != project)
        {
            self.cron_form.error = Some(rust_i18n::t!("settings.cron.changed_project").to_string());
            cx.notify();
            return;
        }
        if let Some(workspace) = &self.cron_form.workspace
            && !self.sidebar.read(cx).rows().iter().any(|row| {
                row.workspace == *workspace
                    && project.0 == row.origin
                    && (!row.archived
                        || self
                            .cron_form
                            .editing
                            .as_ref()
                            .is_some_and(|job| job.workspace.as_ref() == Some(workspace)))
            })
        {
            self.cron_form.error = Some(rust_i18n::t!("settings.cron.changed_scope").to_string());
            cx.notify();
            return;
        }
        let request = ginka_ui::scheduled::save_request(
            project,
            self.cron_form.editing.as_ref(),
            ginka_ui::scheduled::FormValues {
                workspace: self.cron_form.workspace.clone(),
                name: self.cron_form.name.read(cx).value().to_string(),
                schedule: self.cron_form.schedule.read(cx).value().to_string(),
                body: self.cron_form.body.read(cx).value().to_string(),
                precheck: self.cron_form.precheck.read(cx).value().to_string(),
                via: if self.cron_form.chat {
                    ginka_protocol::model::CronVia::Chat
                } else {
                    ginka_protocol::model::CronVia::Terminal
                },
            },
            self.agent_to_start(),
        );
        let link = self.link.clone();
        self.cron_request(
            async move { link.save_cron_job(request).await },
            true,
            window,
            cx,
        );
    }

    /// Switch a job on or off, keeping everything else about it.
    fn toggle_cron_job(
        &mut self,
        job: ginka_protocol::model::CronJob,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = ginka_protocol::rpc::Request::SaveCronJob {
            id: Some(job.id),
            project: job.project,
            workspace: job.workspace,
            session: None,
            name: job.name,
            schedule: job.schedule,
            via: job.via,
            agent: job.agent,
            body: job.body,
            precheck: job.precheck,
            enabled: !job.enabled,
        };
        let link = self.link.clone();
        self.cron_request(
            async move { link.save_cron_job(request).await },
            false,
            window,
            cx,
        );
    }

    /// Save the settings page's new quick command.
    fn save_quick_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.quick_form.name.read(cx).value().to_string();
        let body = self.quick_form.body.read(cx).value().to_string();
        let kind = self.quick_form.kind;
        let project = self
            .quick_form
            .project_only
            .then(|| self.target_project.clone())
            .flatten();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    link.save_quick_command(project, name, kind, body).await
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match saved {
                    Ok(()) => {
                        this.quick_form.error = None;
                        this.quick_form
                            .name
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.quick_form
                            .body
                            .update(cx, |state, cx| state.set_value("", window, cx));
                    }
                    Err(error) => this.quick_form.error = Some(error),
                }
                this.refresh_quick_commands(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Write the open tabs back to `app.json`.
    fn persist_tabs(&mut self) {
        // The workspace on screen is where the next launch opens.
        self.settings.last_workspace = self.session.as_ref().map(|row| row.workspace.0.clone());
        self.settings.open_tabs = self
            .tabs
            .workspaces()
            .into_iter()
            .map(|workspace| workspace.0)
            .collect();
        self.save_settings();
    }

    /// Show whatever a tab holds: its conversation, or a new chat.
    fn show_tab(
        &mut self,
        tab: Option<ginka_ui::tabs::Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tab {
            // The sidebar decides what "selected" means and announces it; the
            // announcement is what swaps the conversation in.
            Some(ginka_ui::tabs::Tab::Workspace(workspace)) => self
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx)),
            Some(ginka_ui::tabs::Tab::New) | None => {
                let project = self.target_project.clone();
                self.start_new_chat(project, window, cx);
            }
        }
        self.persist_tabs();
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closing_active = self.tabs.active_index() == Some(index);
        self.tabs.close(index);
        if closing_active {
            let next = self.tabs.active().cloned();
            self.show_tab(next, window, cx);
        } else {
            self.persist_tabs();
            cx.notify();
        }
    }

    fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.target_project.clone();
        self.start_new_chat(project, window, cx);
    }

    fn on_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_popout() {
            return window.remove_window();
        }
        if let Some(index) = self.tabs.active_index() {
            self.close_tab(index, window, cx);
        }
    }

    /// Close every conversation tab and show the home screen.
    fn close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_popout() {
            return;
        }
        if self.tabs.close_all() > 0 {
            self.show_tab(None, window, cx);
        }
    }

    /// Bring up the agents board, as its rail row does.
    fn open_board(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main_window(true, cx, |main, window, cx| main.open_board(window, cx)) {
            return;
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_place(crate::sidebar::Place::Board, cx)
        });
        self.open_place(crate::sidebar::Place::Board, window, cx);
    }

    fn on_open_board(&mut self, _: &OpenBoard, window: &mut Window, cx: &mut Context<Self>) {
        self.open_board(window, cx);
    }

    fn on_close_all_tabs(&mut self, _: &CloseAllTabs, window: &mut Window, cx: &mut Context<Self>) {
        self.close_all_tabs(window, cx);
    }

    fn on_next_session(&mut self, _: &NextSession, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select_adjacent(true, cx));
    }

    fn on_previous_session(&mut self, _: &PreviousSession, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select_adjacent(false, cx));
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.cycle(true).cloned();
        if tab.is_some() {
            self.show_tab(tab, window, cx);
        }
    }

    fn on_previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.cycle(false).cloned();
        if tab.is_some() {
            self.show_tab(tab, window, cx);
        }
    }

    /// The tab strip: MonoCode's tabs of open conversations, each with its
    /// agent's mark (in the working colour while it works) and a close.
    fn tab_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let rows = self.sidebar.read(cx).shared_rows();
        let active = self.tabs.active_index();
        let tabs: Vec<AnyElement> = self
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let on = active == Some(index);
                let row = match tab {
                    ginka_ui::tabs::Tab::Workspace(workspace) => {
                        rows.iter().find(|row| &row.workspace == workspace)
                    }
                    ginka_ui::tabs::Tab::New => None,
                };
                let title: SharedString = match (tab, row) {
                    (ginka_ui::tabs::Tab::New, _) => rust_i18n::t!("tabs.new").to_string().into(),
                    (_, Some(row)) => row.title.clone(),
                    (ginka_ui::tabs::Tab::Workspace(workspace), None) => workspace
                        .0
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_string()
                        .into(),
                };
                let working =
                    row.is_some_and(|row| row.state == ginka_ui::workspace::AgentState::Working);
                chrome::tab(("centre-tab", index), on, cx)
                    .min_w(px(90.))
                    .max_w(px(240.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(tab) = this.tabs.select_number(index + 1).cloned() {
                            this.show_tab(Some(tab), window, cx);
                        }
                    }))
                    .child(match row {
                        Some(_) if working => Spinner::new()
                            .xsmall()
                            .color(tokens.colors().status_working)
                            .into_any_element(),
                        // The same mark the conversation's sidebar row has.
                        Some(row) => row
                            .agent
                            .logo()
                            .size(px(13.))
                            .text_color(
                                row.agent
                                    .brand_color()
                                    .unwrap_or(tokens.colors().text_secondary),
                            )
                            .into_any_element(),
                        None => {
                            chrome::tab_icon(Icon::new(IconName::Plus), on, cx).into_any_element()
                        }
                    })
                    .child(chrome::tab_label(title).flex_1())
                    .child(
                        chrome::tab_close(("close-tab", index), cx).on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, window, cx);
                            },
                        )),
                    )
                    .into_any_element()
            })
            .collect();
        h_flex()
            .id("centre-tabs")
            .flex_1()
            .min_w_0()
            .gap_1()
            .items_center()
            .overflow_x_scroll()
            .children(tabs)
            .into_any_element()
    }

    /// The project on screen, by its immutable name: the open conversation's,
    /// or the one the next chat would run in.
    fn project_key(&self) -> Option<String> {
        self.session
            .as_ref()
            .map(|row| row.origin.to_string())
            .or_else(|| {
                self.target_project
                    .as_ref()
                    .map(|project| project.0.clone())
            })
    }

    /// What that project is called, which is the reader's name for it when
    /// they gave it one.
    fn project_label(&self, cx: &App) -> Option<SharedString> {
        self.project_key()
            .map(|project| self.sidebar.read(cx).project_title(&project))
    }

    /// Which agent the next prompt would start.
    ///
    /// A workspace decides for itself — it may already hold a conversation
    /// with one — and a chat that has no workspace yet takes what the reader
    /// picked, or the first agent on this machine that is actually usable.
    fn agent_to_start(&self) -> Option<String> {
        // The one used last, while it can still be used.
        let recent = || {
            let recent = self.settings.recent_agent.as_deref()?;
            let agent = self.agents.iter().find(|agent| agent.id == recent)?;
            agent.is_ready().then_some(recent)
        };
        if let Some(row) = self.session.as_ref() {
            let chosen = match &self.chosen_agent {
                Some(chosen) => Some(chosen.as_str()),
                None if row.session.is_none() => recent(),
                None => None,
            };
            return Some(row.agent_to_start(&self.agents, chosen));
        }
        if let Some(chosen) = self.chosen_agent.as_deref().or_else(recent) {
            return Some(chosen.to_string());
        }
        self.agents
            .iter()
            .find(|agent| agent.is_ready())
            .or_else(|| self.agents.first())
            .map(|agent| agent.id.clone())
    }

    /// Where the folded transcript for `session` has reached.
    ///
    /// A different session reads as position zero, because its transcript has
    /// not been read at all yet.
    fn transcript_cursor(&self, session: &SessionId) -> u64 {
        match &self.transcript_of {
            Some(current) if current == session => self.transcript.cursor(),
            _ => 0,
        }
    }

    /// Fold a page of transcript entries in.
    ///
    /// A page that reveals a hole — the daemon published something this window
    /// never saw — drops the folded transcript and starts again from the
    /// beginning of the session, because a transcript with a gap in it reads
    /// as a conversation that did not happen.
    fn fold(&mut self, session: &SessionId, entries: &[TranscriptEntry], cx: &mut Context<Self>) {
        // A transcript read from storage is history, and history is shown
        // whole: watching a conversation you have already had being typed out
        // is a pointless wait.
        if self.start_fresh {
            return;
        }
        // One that was just turned to is empty until its page is here.
        let opening = self.transcript_of.as_ref() != Some(session) || self.transcript.cursor() == 0;
        if opening {
            // The latest page, when the session is longer than one.
            self.transcript = Transcript::starting_at(entries.first().map_or(1, |entry| entry.seq));
            self.transcript_of = Some(session.clone());
            self.reveal.reset();
        }
        if entries.is_empty() {
            return;
        }
        if let Applied::Gap { expected } = self.transcript.extend(entries) {
            tracing::warn!(%session, expected, "transcript gap; re-reading the session");
            self.transcript = Transcript::new();
            self.reveal.reset();
        }
        if opening {
            self.reveal.show_all(
                self.transcript
                    .tail()
                    .map(|tail| tail.chars().count())
                    .unwrap_or(0),
            );
        }
        self.scroll_to_search_hit();
        self.show_pending_entry(cx);
        cx.notify();
    }

    /// Scroll to the entry a result was opened at, once its conversation is
    /// on screen, reading the pages it is on first.
    fn show_pending_entry(&mut self, cx: &mut Context<Self>) {
        let Some((session, seq)) = self.pending_entry.take() else {
            return;
        };
        if self.transcript_of.as_ref() != Some(&session) || self.transcript.cursor() == 0 {
            // Unless the reader went elsewhere, it is still on its way.
            if self.pending_conversation.is_some() || self.shown_session() == Some(&session) {
                self.pending_entry = Some((session, seq));
            }
        } else if let Some(index) = self.transcript.block_index_for_seq(seq) {
            self.show_transcript_block(index);
        } else if seq < self.transcript.first_seq() {
            self.show_earlier(Some(seq), cx);
        }
    }

    /// Fold one pushed event straight in.
    ///
    /// The push carries the event and its position, so there is nothing to go
    /// back and fetch: this is what makes an agent's text appear as it is
    /// produced rather than a round trip later. A push from beyond the next
    /// position means something was missed, and the caller re-reads instead.
    fn fold_pushed(
        &mut self,
        session: &SessionId,
        entry: TranscriptEntry,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.transcript_of.as_ref() != Some(session) {
            return false;
        }
        match self.transcript.apply(&entry) {
            Applied::Added => {
                cx.notify();
                true
            }
            Applied::AlreadySeen => true,
            Applied::Gap { .. } => false,
        }
    }

    /// Walk the answer onto the screen, one drawn frame at a time.
    ///
    /// Ported from bokuweb/pedro: this runs from `render` rather than from a
    /// timer, and that is the point. At a fixed beat each step has to carry
    /// whatever the agent produced in that beat, which is a chunk however
    /// smoothly the rate was eased into it. Asking for the next frame is what
    /// keeps it going; with nothing left to write nothing is asked for, and
    /// the window goes back to sleep.
    fn write_a_little_more(&mut self, window: &mut Window) {
        self.sync_transcript_list();
        self.follow_the_answer();

        let arrived = self
            .transcript
            .tail()
            .map(|tail| tail.chars().count())
            .unwrap_or(0);
        if self.reveal.advance(arrived) {
            window.request_animation_frame();
        }
    }

    /// Keep the foot of the conversation in view while it is being written.
    ///
    /// The list follows its tail itself: it stops when the reader scrolls
    /// up, and picks the tail up again when they come back to the foot.
    /// What is left here is to tell the rest of the window which it is doing.
    fn follow_the_answer(&mut self) {
        self.transcript_follows = self.transcript_list.is_following_tail();
    }

    /// Follow the answer again from its foot, as sending a prompt does.
    fn follow_transcript(&mut self) {
        self.transcript_follows = true;
        self.transcript_list.set_follow_mode(FollowMode::Tail);
    }

    /// Bring block `index` to the top of the transcript, which stops
    /// following the answer.
    fn show_transcript_block(&mut self, index: usize) {
        self.work_reveal = Some(index);
        self.transcript_follows = false;
        self.transcript_list.scroll_to(ListOffset {
            item_ix: index + self.earlier_item(),
            offset_in_item: px(0.),
        });
    }

    /// 1 while the list starts with *Show earlier* — the conversation opened
    /// on its latest page — and 0 once it holds everything.
    fn earlier_item(&self) -> usize {
        usize::from(self.transcript.has_earlier())
    }

    /// Read the page before the one the transcript starts at, and fold the
    /// conversation again from there, keeping the reader where they were; or
    /// every page back to the one with entry `to`, and scroll there.
    fn show_earlier(&mut self, to: Option<u64>, cx: &mut Context<Self>) {
        let Some(session) = self.transcript_of.clone() else {
            return;
        };
        let first = self.transcript.first_seq();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let reading = link.clone();
            let asked = session.clone();
            let (start, entries) = cx
                .background_spawn(async move {
                    let page = reading
                        .transcript_tail(
                            &asked,
                            Some(to.map_or(first, |to| to + 1)),
                            TRANSCRIPT_PAGE,
                        )
                        .await;
                    let start = page.first().map_or(first, |entry| entry.seq);
                    let entries = reading.transcript(&asked, start.saturating_sub(1)).await;
                    (start, entries)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.transcript_of.as_ref() != Some(&session) || start >= first {
                    return;
                }
                let mut transcript = Transcript::starting_at(start);
                if matches!(transcript.extend(&entries), Applied::Gap { .. }) {
                    return;
                }
                let keep = transcript.block_index_for_seq(to.unwrap_or(first));
                this.transcript = transcript;
                this.transcript_list.reset(0);
                this.sync_transcript_list();
                if let Some(keep) = keep {
                    this.show_transcript_block(keep);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Tell the list what changed in the transcript since the last frame:
    /// the blocks from the first one touched are measured again, and none
    /// before it.
    fn sync_transcript_list(&mut self) {
        let offset = self.earlier_item();
        let count = self.transcript.blocks().len() + 1 + offset;
        let old = self.transcript_list.item_count();
        let changed = self.transcript.take_changed();
        let rearranged = self.lay_out_work(changed.is_some());
        let changed = [changed, rearranged]
            .into_iter()
            .flatten()
            .min()
            .map(|block| block + offset);
        if old == 0 || old > count {
            // Another conversation, or this one read again from the start.
            self.transcript_list.reset(count);
            if self.transcript_follows {
                self.transcript_list.set_follow_mode(FollowMode::Tail);
            }
            return;
        }
        // The activity line, last, changes with every state the agent is in.
        let from = changed.unwrap_or(old - 1).min(old - 1);
        self.transcript_list.splice(from..old, count - from);
    }

    /// Bring the work layout up to date, and say which block it changed from.
    fn lay_out_work(&mut self, changed: bool) -> Option<usize> {
        let blocks = self.transcript.blocks();
        let of = self
            .transcript_of
            .clone()
            .map(|session| (session, self.transcript.first_seq()));
        let another = self.work_of != of;
        if another {
            self.work_of = of;
            self.work_opened = Default::default();
        }
        if let Some(index) = self.work_reveal.take() {
            self.work_opened.reveal(blocks, index);
            self.work_stale = true;
        }
        if !(another || changed || self.work_stale || self.work.len() != blocks.len()) {
            return None;
        }
        self.work_stale = false;
        let mut work = ginka_ui::work::layout(blocks, &self.work_opened, self.settings.steps);
        // A turn that ends while the reader is up in its steps stays open:
        // folding it would take the line they are reading away.
        if !another && !self.transcript_follows && !self.work.is_empty() {
            let ended = work
                .iter()
                .filter_map(|place| match place.heading {
                    Some(ginka_ui::work::Heading::Work { turn, end, .. })
                        if end >= self.work.len() =>
                    {
                        Some(turn)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            if !ended.is_empty() {
                self.work_opened.turns.extend(ended);
                work = ginka_ui::work::layout(blocks, &self.work_opened, self.settings.steps);
            }
        }
        let first = ginka_ui::work::first_change(&self.work, &work);
        self.work = work;
        first
    }

    /// Put the workspace back to a checkpoint, and read the transcript again.
    ///
    /// The transcript is not rewound with it: what the agent said still
    /// happened, and a conversation that edits itself to match the files is a
    /// worse record than one that shows the work being undone.
    fn rewind(&mut self, checkpoint: ginka_protocol::CheckpointId, cx: &mut Context<Self>) {
        self.rewinding = None;
        self.forking = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |_, cx| {
            cx.background_spawn(async move { link.restore(&checkpoint).await })
                .await;
        })
        .detach();
    }

    /// Undo a completed turn with daemon-side guards and visible refusals.
    fn undo_turn(&mut self, checkpoint: ginka_protocol::CheckpointId, cx: &mut Context<Self>) {
        if self.undoing.is_some() {
            return;
        }
        self.undoing = Some(checkpoint.clone());
        self.undo_error = None;
        self.rewinding = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let requested = checkpoint.clone();
            let result = cx
                .background_spawn(async move { link.undo_turn(&requested).await })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.undoing = None;
                match result {
                    Ok(()) => {
                        if let Some(point) = this
                            .checkpoints
                            .iter_mut()
                            .find(|point| point.id == checkpoint)
                        {
                            point.can_undo = false;
                        }
                    }
                    Err(error) => this.undo_error = Some((checkpoint, error)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// What the Git and Files surfaces work on: the workspace on screen, or the one of
    /// its other repositories chosen there.
    fn repository_target(&self, cx: &App) -> Option<WorkspaceId> {
        let workspace = &self.session.as_ref()?.workspace;
        let chosen = self.surfaces.read(cx).shown_repository();
        Some(
            chosen
                .map(|known| &known.id)
                // The surface hears of another workspace when it is drawn.
                .filter(|id| id.workspace() == *workspace)
                .unwrap_or(workspace)
                .clone(),
        )
    }

    /// Commit the workspace's work, and say so if git would not.
    fn commit(
        &mut self,
        message: String,
        only_staged: bool,
        then: crate::surfaces::CommitThen,
        amend: bool,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        use crate::surfaces::CommitThen;
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let (committed, after) = cx
                .background_spawn(async move {
                    let committed = link
                        .commit(&workspace, message, !only_staged, amend, paths)
                        .await;
                    // Only after a commit that went in: pushing or opening a
                    // pull request for the previous state is not what was asked.
                    let after = match (&committed, then) {
                        (Err(_), _) | (Ok(_), CommitThen::Nothing) => None,
                        (Ok(_), CommitThen::Push) => {
                            Some(link.push(&workspace, false).await.map(|_| None))
                        }
                        (Ok(_), CommitThen::PullRequest) => {
                            Some(link.create_pull_request(&workspace).await.map(Some))
                        }
                    };
                    (committed, after)
                })
                .await;
            surfaces.update(cx, |surfaces, cx| {
                surfaces.set_commit_result(committed.clone().err(), cx);
                match after {
                    Some(Ok(Some(url))) => surfaces.set_pull_request(Ok(url), cx),
                    Some(Err(error)) if then == CommitThen::PullRequest => {
                        surfaces.set_pull_request(Err(error), cx)
                    }
                    Some(Err(error)) => surfaces.set_git_sync_result(Some(error), cx),
                    None if then == CommitThen::PullRequest => surfaces.abandon_pull_request(cx),
                    _ => {}
                }
            });
        })
        .detach();
    }

    /// Synchronize the selected branch through the daemon-owned git path.
    /// Re-read the workspace list, which something announced is stale.
    ///
    /// Apart from whoever heard it: the list waits on a `git status` per
    /// worktree, and the next thing announced is often an agent's text.
    fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        if !self.rows_refresh.ask() {
            return;
        }
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            while pull_rows(&this, &link, cx).await.is_ok() {
                let again = this.update(cx, |this, _| this.rows_refresh.finished());
                if !again.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Put the stack of the workspace on screen back in order.
    fn restack(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |this, cx| {
            let asking = link.clone();
            let outcome = cx
                .background_spawn(async move { asking.restack(workspace).await })
                .await;
            pull_rows(&this, &link, cx).await.ok();
            // What is left to do stays on the surface; the rest is a notice.
            let (left, done) = match outcome {
                Err(refused) => (Some(refused), None),
                Ok(done) => {
                    let said = ginka_ui::stack::summary(&done);
                    if done.stopped.is_some() || done.problem.is_some() {
                        (Some(said), None)
                    } else {
                        (None, Some(said))
                    }
                }
            };
            surfaces.update(cx, |surfaces, cx| surfaces.set_restacked(left, cx));
            if let Some(done) = done {
                this.update(cx, |this, cx| this.show_notice(done, cx)).ok();
            }
        })
        .detach();
    }

    fn sync_git(&mut self, action: RemoteAction, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let outcome = cx
                .background_spawn(async move {
                    match action {
                        RemoteAction::Push => link.push(&workspace, false).await,
                        RemoteAction::PushWithLease => link.push(&workspace, true).await,
                        RemoteAction::Pull => link.pull(&workspace).await,
                        RemoteAction::Sync => link.sync(&workspace).await,
                    }
                })
                .await;
            surfaces.update(cx, |surfaces, cx| match action {
                RemoteAction::Push | RemoteAction::PushWithLease => surfaces.set_push_result(
                    outcome.err(),
                    action == RemoteAction::PushWithLease,
                    cx,
                ),
                _ => surfaces.set_git_sync_result(outcome.err(), cx),
            });
        })
        .detach();
    }

    /// Ask the daemon for a commit message. The answer comes back as an
    /// event, which is what keeps a model's thirty seconds off the request
    /// path; only a refusal to *start* is reported here.
    fn generate_commit_message(
        &mut self,
        generation_id: String,
        only_staged: bool,
        paths: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let requested_id = generation_id.clone();
            let outcome = cx
                .background_spawn(async move {
                    link.generate_commit_message(&workspace, requested_id, only_staged, paths)
                        .await
                })
                .await;
            if let Err(error) = outcome {
                surfaces.update(cx, |surfaces, cx| {
                    surfaces.set_generated(Some(&generation_id), None, Some(error), cx)
                });
            }
        })
        .detach();
    }

    /// Put a file into the next commit, or take it back out.
    fn stage(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { link.stage(&workspace, &path, staged).await })
                .await;
            // The staged set and the diff both moved; the refresh reads both.
            this.update(cx, |this, cx| this.refresh_changes(cx)).ok();
        })
        .detach();
    }

    /// Move one exact hunk across the index boundary and surface stale views.
    fn stage_hunk(&mut self, path: String, header: String, staged: bool, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    link.stage_hunk(&workspace, &path, &header, staged).await
                })
                .await;
            surfaces.update(cx, |surfaces, cx| {
                surfaces.set_git_sync_result(outcome.err(), cx)
            });
            this.update(cx, |this, cx| this.refresh_changes(cx)).ok();
        })
        .detach();
    }

    /// Permanently discard one exact unstaged hunk and surface stale views.
    fn revert_hunk(&mut self, path: String, header: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { link.revert_hunk(&workspace, &path, &header).await })
                .await;
            surfaces.update(cx, |surfaces, cx| {
                surfaces.set_git_sync_result(outcome.err(), cx)
            });
            this.update(cx, |this, cx| this.refresh_changes(cx)).ok();
        })
        .detach();
    }

    /// Throw away a file's uncommitted work.
    fn revert(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { link.revert(&workspace, &path).await })
                .await;
            this.update(cx, |this, cx| this.refresh_changes(cx)).ok();
        })
        .detach();
    }

    /// Re-read the diff, the staged set and the comments for the workspace on
    /// screen, without waiting for the next tick.
    fn refresh_changes(&mut self, cx: &mut Context<Self>) {
        let has_worktree = self.session.is_some();
        self.surfaces.update(cx, |surfaces, cx| {
            surfaces.set_has_worktree(has_worktree, cx)
        });
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let context_lines = surfaces.read(cx).diff_context();
        let asked = workspace.clone();
        cx.spawn(async move |this, cx| {
            let (changes, staged_changes, comments) = cx
                .background_spawn(async move {
                    let changes = link
                        .changes_with_context(
                            &workspace,
                            ginka_protocol::ChangeSource::Unstaged,
                            context_lines,
                        )
                        .await;
                    let staged_changes = link
                        .changes_with_context(
                            &workspace,
                            ginka_protocol::ChangeSource::Staged,
                            context_lines,
                        )
                        .await;
                    let comments = link.comments(&workspace).await;
                    (changes, staged_changes, comments)
                })
                .await;
            let still_shown = this
                .read_with(cx, |this, cx| this.repository_target(cx) == Some(asked))
                .unwrap_or(false);
            if !still_shown {
                return;
            }
            surfaces.update(cx, |surfaces, cx| {
                if surfaces.diff_context() != context_lines {
                    return;
                }
                surfaces.set_changes(changes, cx);
                let staged = staged_changes
                    .as_ref()
                    .map(|changes| changes.files.iter().map(|file| file.path.clone()).collect())
                    .unwrap_or_default();
                surfaces.set_staged_changes(staged_changes, cx);
                surfaces.set_staged(staged, cx);
                surfaces.set_comments(comments, cx);
            });
        })
        .detach();
    }

    /// Refresh bounded history only while the reader has expanded it.
    /// Read what one commit did, for the Git surface's commit view.
    fn open_commit(&mut self, commit: ginka_protocol::model::GitCommit, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let context_lines = surfaces.read(cx).diff_context();
        cx.spawn(async move |_, cx| {
            let id = commit.id.clone();
            let changes = cx
                .background_spawn(async move {
                    link.changes_with_context(
                        &workspace,
                        ginka_protocol::ChangeSource::Commit { commit: id },
                        context_lines,
                    )
                    .await
                })
                .await;
            // An empty answer rather than none: a commit git could not show
            // is still one the reader asked about, and "reading…" forever
            // would be a lie.
            let changes = changes.unwrap_or(ginka_protocol::model::Changes {
                source: ginka_protocol::ChangeSource::Commit {
                    commit: commit.id.clone(),
                },
                files: Vec::new(),
            });
            surfaces.update(cx, |surfaces, cx| {
                if surfaces.diff_context() == context_lines {
                    surfaces.show_commit(commit, Some(changes), cx);
                }
            });
        })
        .detach();
    }

    /// Read one checkpoint's saved turn snapshots for the Git surface.
    fn open_turn(&mut self, checkpoint: ginka_protocol::model::Checkpoint, cx: &mut Context<Self>) {
        let workspace = checkpoint.workspace.clone();
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let context_lines = surfaces.read(cx).diff_context();
        cx.spawn(async move |_, cx| {
            let source = ginka_protocol::ChangeSource::Turn {
                checkpoint: checkpoint.id.clone(),
            };
            let changes = cx
                .background_spawn(async move {
                    link.changes_with_context(&workspace, source, context_lines)
                        .await
                })
                .await
                .ok_or_else(|| rust_i18n::t!("surface.git.turn_read_error").to_string());
            surfaces.update(cx, |surfaces, cx| {
                if surfaces.diff_context() == context_lines {
                    surfaces.show_turn(checkpoint, Some(changes), cx);
                }
            });
        })
        .detach();
    }

    /// Push the branch and open a pull request for it (`gh pr create`).
    /// Ask the daemon to have an agent write the pull request and open it.
    /// Only a refusal to start comes back here; the outcome is the
    /// `PullRequestOpened` event.
    fn create_generated_pull_request(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            self.surfaces.update(cx, |surfaces, cx| {
                surfaces.set_pull_request(
                    Err(rust_i18n::t!("surface.git.create_pr.no_workspace").to_string()),
                    cx,
                )
            });
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let started = cx
                .background_spawn(
                    async move { link.create_generated_pull_request(&workspace).await },
                )
                .await;
            if let Err(error) = started {
                surfaces.update(cx, |surfaces, cx| surfaces.set_pull_request(Err(error), cx));
            }
        })
        .detach();
    }

    fn create_pull_request(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            self.surfaces.update(cx, |surfaces, cx| {
                surfaces.set_pull_request(
                    Err(rust_i18n::t!("surface.git.create_pr.no_workspace").to_string()),
                    cx,
                )
            });
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_spawn(async move { link.create_pull_request(&workspace).await })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_pull_request(result, cx));
        })
        .detach();
    }

    /// Put the project on GitHub, and say where it is.
    fn publish_project(&mut self, cx: &mut Context<Self>) {
        let Some((project, _)) = self.session.as_ref().and_then(|row| row.workspace.parts()) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_spawn(async move { link.publish_project(project).await })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_published(result, cx));
        })
        .detach();
    }

    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let history = cx
                .background_spawn(async move { link.history(&workspace, 50).await })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_history(history, cx));
        })
        .detach();
    }

    /// Find the workspace's files that match what was typed into the finder.
    fn find_files(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let scope = self.surfaces.read(cx).file_search_scope();
        let Some(project) = self.target_project.clone() else {
            return;
        };
        let target = scope.target(workspace.clone(), project);
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        if query.trim().is_empty() {
            surfaces.update(cx, |surfaces, cx| {
                surfaces.begin_file_tree(workspace.clone(), cx)
            });
            cx.spawn(async move |_, cx| {
                let requested_workspace = workspace.clone();
                let (files, truncated) = cx
                    .background_spawn(async move { link.file_tree(&workspace).await })
                    .await;
                surfaces.update(cx, |surfaces, cx| {
                    surfaces.set_file_tree(requested_workspace, files, truncated, cx);
                });
            })
            .detach();
            return;
        }
        if let ginka_ui::file_search::FileSearchTarget::Project(project) = target {
            surfaces.update(cx, |surfaces, cx| {
                surfaces.begin_project_search(project.clone(), query.clone(), cx)
            });
            cx.spawn(async move |_, cx| {
                let requested_project = project.clone();
                let requested_query = query.clone();
                let (files, matches) = cx
                    .background_spawn(async move { link.search_project(&project, &query).await })
                    .await;
                surfaces.update(cx, |surfaces, cx| {
                    surfaces.set_project_matches(
                        requested_project,
                        requested_query,
                        files,
                        matches,
                        cx,
                    );
                });
            })
            .detach();
            return;
        }
        let asked = workspace.clone();
        cx.spawn(async move |this, cx| {
            let (found, matched) = cx
                .background_spawn(async move {
                    // Both at once: a reader who knows what the code says and
                    // not what it is called is asking the same question.
                    let found = link.files(&workspace, &query).await;
                    let matched = link.search_content(&workspace, &query).await;
                    (found, matched)
                })
                .await;
            // What is found is opened in the repository that is shown.
            let still_shown = this
                .read_with(cx, |this, cx| this.repository_target(cx) == Some(asked))
                .unwrap_or(false);
            if !still_shown {
                return;
            }
            surfaces.update(cx, |surfaces, cx| {
                surfaces.set_files(found, cx);
                surfaces.set_matches(matched, cx);
            });
        })
        .detach();
    }

    /// Open a project-search hit, switching the centre column when necessary.
    fn open_workspace_file(
        &mut self,
        workspace: WorkspaceId,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repository_root(&workspace).is_some() {
            let place = ginka_ui::editor::FilePlace { workspace, path };
            self.open_file_in(place, false, window, cx);
            return;
        }
        let switch_to = workspace.workspace();
        self.pending_file_open = Some((workspace, path));
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select_workspace(&switch_to, cx));
    }

    /// Where the workspace on screen has a repository, if `id` is one of its.
    fn repository_root(&self, id: &WorkspaceId) -> Option<std::path::PathBuf> {
        let row = self.session.as_ref()?;
        if row.workspace == *id {
            return Some(row.path.clone());
        }
        row.repositories
            .iter()
            .find(|known| known.id == *id)
            .map(|known| known.path.clone())
    }

    /// Which repository of the workspace on screen a path an agent named is
    /// in. A relative one is in the workspace's own, where the agent works.
    fn place_of(&self, path: String) -> Option<ginka_ui::editor::FilePlace> {
        let row = self.session.as_ref()?;
        let named = std::path::Path::new(&path);
        let (workspace, path) = std::iter::once((&row.workspace, &row.path))
            .chain(
                row.repositories
                    .iter()
                    .map(|known| (&known.id, &known.path)),
            )
            .find_map(|(id, root)| {
                let inside = named.strip_prefix(root).ok()?;
                Some((id, inside.to_string_lossy().into_owned()))
            })
            .unwrap_or((&row.workspace, path));
        Some(ginka_ui::editor::FilePlace {
            workspace: workspace.clone(),
            path,
        })
    }

    /// Show a file the conversation or a terminal named.
    fn open_file(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.place_of(path) {
            self.open_file_in(place, false, window, cx);
        }
    }

    /// Show a file the conversation or a terminal named, at `range`.
    fn open_file_at(
        &mut self,
        path: String,
        range: lsp_types::Range,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(place) = self.place_of(path) {
            let target = ginka_ui::editor::DefinitionTarget {
                path: place.path,
                range,
            };
            self.open_definition(&place.workspace, target, window, cx);
        }
    }

    /// Read a file and show it in the files surface.
    fn open_file_in(
        &mut self,
        place: ginka_ui::editor::FilePlace,
        from_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repository_root(&place.workspace) else {
            return;
        };
        let should_read = self.surfaces.update(cx, |surfaces, cx| {
            surfaces.begin_file_open(
                place.workspace.clone(),
                place.path.clone(),
                from_history,
                cx,
            )
        });
        if should_read {
            self.read_file_in(place, root, window, cx);
        }
    }

    /// Open a language-server definition in the repository it was asked from
    /// and select it.
    fn open_definition(
        &mut self,
        workspace: &WorkspaceId,
        target: ginka_ui::editor::DefinitionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repository_root(workspace) else {
            return;
        };
        let place = ginka_ui::editor::FilePlace {
            workspace: workspace.clone(),
            path: target.path.clone(),
        };
        let should_read = self.surfaces.update(cx, |surfaces, cx| {
            surfaces.begin_definition_open(workspace.clone(), target, window, cx)
        });
        if should_read {
            self.read_file_in(place, root, window, cx);
        }
    }

    /// Read a file the surface is waiting for, and hand it over.
    fn read_file_in(
        &mut self,
        place: ginka_ui::editor::FilePlace,
        root: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let asked = place.clone();
        cx.spawn_in(window, async move |_, cx| {
            let file = cx
                .background_spawn(
                    async move { link.read_file(&asked.workspace, &asked.path).await },
                )
                .await;
            let _ = surfaces.update_in(cx, |surfaces, window, cx| {
                surfaces.set_file(place.workspace, root, place.path, file, window, cx)
            });
        })
        .detach();
    }

    /// Save the current editor buffer without overwriting a concurrent edit.
    fn save_file(
        &mut self,
        workspace: WorkspaceId,
        path: String,
        text: String,
        expected_revision: String,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let saved_workspace = workspace.clone();
        let saved_path = path.clone();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_spawn(async move {
                    link.write_file(&workspace, &path, text, expected_revision)
                        .await
                })
                .await;
            surfaces.update(cx, |surfaces, cx| match result {
                Ok(file) => surfaces.set_file_saved(&saved_workspace, file, cx),
                Err(error) => {
                    surfaces.set_file_save_error(&saved_workspace, &saved_path, error, cx)
                }
            });
        })
        .detach();
    }

    /// Ask the daemon to open the selected saved file in a host editor.
    fn open_external_editor(
        &mut self,
        workspace: WorkspaceId,
        path: String,
        line: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        let shown_workspace = workspace.clone();
        let shown_path = path.clone();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_spawn(async move {
                    link.open_external_editor(&workspace, &path, line).await
                })
                .await;
            if let Err(error) = result {
                surfaces.update(cx, |surfaces, cx| {
                    surfaces.set_file_save_error(&shown_workspace, &shown_path, error, cx)
                });
            }
        })
        .detach();
    }

    /// Add an editor selection's source location to the current chat draft.
    fn add_file_reference(&mut self, reference: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value();
        let draft = ginka_ui::editor::append_reference(&draft, reference);
        self.fill_composer(draft, window, cx);
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// Add a sanitized inspect-mode bundle to the current chat draft.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn add_browser_context(&mut self, context: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value();
        let draft = ginka_ui::browser::append_context(&draft, context);
        self.fill_composer(draft, window, cx);
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// Append a transcript message to the draft as a Markdown quote.
    fn quote_in_composer(&mut self, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value();
        let draft = ginka_ui::composer::append_quote(&draft, message);
        self.fill_composer(draft, window, cx);
        self.composer.focus_handle(cx).focus(window, cx);
    }

    /// Actions shared by the readable messages in a transcript.
    /// *Edit* on a sent prompt, where running it again is possible: the
    /// conversation is not working, and the block maps to a stored prompt.
    fn edit_prompt_button(
        &self,
        index: usize,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.is_working() || self.session.as_ref()?.session.is_none() {
            return None;
        }
        let seq = self.transcript.seq_for_block(index)?;
        let text = text.to_string();
        Some(
            Button::new(SharedString::from(format!("edit-prompt-{index}")))
                .ghost()
                .small()
                .icon(Icon::empty().path(ginka_ui::assets::icon::SQUARE_PEN))
                .accessibility_label(rust_i18n::t!("transcript.edit").to_string())
                .tooltip(rust_i18n::t!("transcript.edit.tooltip").to_string())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.edit_prompt(seq, text.clone(), window, cx)
                }))
                .into_any_element(),
        )
    }

    /// A message's actions: one quiet row under it, brought up to full
    /// strength while the pointer is over the message (`message_group`).
    fn message_actions(
        &self,
        index: usize,
        role: &'static str,
        message: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let copied: SharedString = message.to_string().into();
        let quoted = copied.clone();
        let citation = self.session.as_ref().and_then(|row| {
            let seq = self.transcript.seq_for_block(index)?;
            let title = row.title.as_ref();
            let cited = ginka_ui::mentions::citation(row.session.as_ref()?, title, Some(seq));
            Some(format!("@{cited} "))
        });
        h_flex()
            .id(SharedString::from(format!("actions-{role}-{index}")))
            .gap_0p5()
            .opacity(0.5)
            .group_hover(message_group(index), |this| this.opacity(1.))
            .child(
                Button::new(SharedString::from(format!("copy-{role}-{index}")))
                    .ghost()
                    .small()
                    .icon(IconName::Copy)
                    .accessibility_label(rust_i18n::t!("transcript.copy").to_string())
                    .tooltip(rust_i18n::t!("transcript.copy.tooltip").to_string())
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()))
                    }),
            )
            .child(
                Button::new(SharedString::from(format!("quote-{role}-{index}")))
                    .ghost()
                    .small()
                    .icon(Icon::empty().path(ginka_ui::assets::icon::QUOTE))
                    .accessibility_label(rust_i18n::t!("transcript.quote").to_string())
                    .tooltip(rust_i18n::t!("transcript.quote.tooltip").to_string())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let selection = TextSelection::selected_text(window, cx);
                        let target = ginka_ui::transcript::quote_target(&quoted, &selection);
                        this.quote_in_composer(target, window, cx)
                    })),
            )
            .children(citation.map(|citation| {
                Button::new(SharedString::from(format!("cite-{role}-{index}")))
                    .ghost()
                    .small()
                    .icon(Icon::empty().path(ginka_ui::assets::icon::AT_SIGN))
                    .accessibility_label(rust_i18n::t!("transcript.cite").to_string())
                    .tooltip(rust_i18n::t!("transcript.cite.tooltip").to_string())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(citation.clone()));
                        this.show_notice(rust_i18n::t!("transcript.cite.copied").to_string(), cx);
                    }))
            }))
    }

    /// Start a shell if this workspace has none running: someone who asked for
    /// the terminal has said what they want, and an empty panel with a button
    /// in it would ask them again.
    fn open_first_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        if !self.terminals.is_empty() {
            return;
        }
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let asked = workspace.clone();
            let running = cx
                .background_spawn(async move { link.terminals(&asked).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                let still_here =
                    this.session.as_ref().map(|row| &row.workspace) == Some(&workspace);
                if running.is_empty()
                    && still_here
                    && this.terminals.is_empty()
                    && this.terminal_on_screen(cx)
                {
                    this.open_terminal(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Start a shell in the workspace on screen.
    ///
    /// Sized for the dock as it is now, and focused, because someone who
    /// opened a terminal means to type in it.
    fn open_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_terminal_with_input(None, false, window, cx);
    }

    /// Start a shell and optionally paste initial input once the daemon owns it.
    fn open_terminal_with_input(
        &mut self,
        input: Option<String>,
        split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        let (rows, cols) = self.terminal_grid(split);
        let link = self.link.clone();
        self.terminal_focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    let terminal = link.open_terminal(&workspace, rows, cols).await;
                    if let (Some(terminal), Some(input)) = (&terminal, input) {
                        link.write_terminal(terminal, input).await;
                    }
                    terminal
                })
                .await;
            if let Some(terminal) = opened {
                this.update(cx, |this, cx| {
                    let title = this.terminals.tabs().len() + 1;
                    this.terminal_search = None;
                    if split {
                        this.terminals
                            .open_split(terminal, format!("shell {title}"), rows, cols);
                        this.resize_terminal(cx);
                    } else {
                        this.terminals
                            .open(terminal, format!("shell {title}"), rows, cols);
                        this.resize_terminal(cx);
                    }
                    this.persist();
                    // The daemon is the one that names them, and it numbers
                    // them per workspace: adopting straight afterwards is how
                    // two windows agree on what a tab is called.
                    this.adopt_terminals(cx);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Add a daemon terminal beside the active pane, or collapse the split.
    fn toggle_terminal_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminals.split_ids().is_some() {
            self.terminals.unsplit();
            self.resize_terminal(cx);
            self.persist();
            self.terminal_focus.focus(window, cx);
            cx.notify();
        } else {
            self.open_terminal_with_input(None, true, window, cx);
        }
    }

    /// Paste an editor selection into the terminal without appending Return.
    fn write_terminal_selection(
        &mut self,
        selection: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bring_terminals_on_screen(cx);
        self.terminal_focus.focus(window, cx);
        let Some(terminal) = self.terminals.active_id() else {
            self.open_terminal_with_input(Some(selection), false, window, cx);
            return;
        };
        self.send_to_terminal(terminal, selection);
    }

    /// Start or refresh semantic indexing in a visible daemon terminal.
    fn index_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.index_starting {
            return;
        }
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        self.bring_terminals_on_screen(cx);
        let (rows, cols) = self.dock_size();
        self.index_starting = true;
        self.index_error = None;
        self.terminal_focus.focus(window, cx);
        cx.notify();

        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.index_workspace(&workspace, rows, cols).await })
                .await;
            this.update(cx, |this, cx| {
                this.index_starting = false;
                match result {
                    Ok(terminal) => {
                        let title = this.terminals.tabs().len() + 1;
                        this.terminal_search = None;
                        this.terminals
                            .open(terminal, format!("shell {title}"), rows, cols);
                        this.resize_terminal(cx);
                        this.persist();
                        this.adopt_terminals(cx);
                    }
                    Err(error) => this.index_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Read the selected project's skills plus the user's own from the daemon.
    fn refresh_skills(&mut self, cx: &mut Context<Self>) {
        let project_available = self.target_project.is_some();
        self.surfaces.update(cx, |surfaces, cx| {
            surfaces.set_skill_project_available(project_available, cx);
            surfaces.begin_skill_refresh(cx);
        });
        let link = self.link.clone();
        let project = self.target_project.clone();
        let expected_project = project.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.skills(project).await })
                .await;
            this.update(cx, |this, cx| {
                if this.target_project == expected_project {
                    this.surfaces
                        .update(cx, |surfaces, cx| surfaces.set_skills(result, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Create a shared skill and refresh its grouped library.
    fn create_skill(
        &mut self,
        name: String,
        description: String,
        body: String,
        project: bool,
        cx: &mut Context<Self>,
    ) {
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.begin_skill_create(cx));
        let link = self.link.clone();
        let selected_project = self.target_project.clone();
        let expected_project = selected_project.clone();
        let create_project = if project {
            selected_project.clone()
        } else {
            None
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    link.create_skill(name, description, body, create_project)
                        .await?;
                    link.skills(selected_project.clone()).await
                })
                .await;
            this.update(cx, |this, cx| {
                if this.target_project == expected_project {
                    this.surfaces
                        .update(cx, |surfaces, cx| surfaces.set_skills(result, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Enable or disable every installed copy of one grouped skill.
    fn set_skill_enabled(&mut self, name: String, enabled: bool, cx: &mut Context<Self>) {
        self.surfaces.update(cx, |surfaces, cx| {
            surfaces.begin_skill_change(name.clone(), cx)
        });
        let link = self.link.clone();
        let mutation_project = self.target_project.clone();
        let listing_project = mutation_project.clone();
        let expected_project = mutation_project.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    link.set_skill_enabled(name, enabled, mutation_project)
                        .await?;
                    link.skills(listing_project).await
                })
                .await;
            this.update(cx, |this, cx| {
                if this.target_project == expected_project {
                    this.surfaces
                        .update(cx, |surfaces, cx| surfaces.set_skills(result, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Persist a provider toggle and refresh the daemon's visible catalogue.
    fn set_provider_enabled(
        &mut self,
        provider: ginka_protocol::ProviderKind,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    link.set_provider_enabled(provider, enabled).await?;
                    Ok::<_, String>((link.provider_settings().await, link.agents().await))
                })
                .await;
            if let Ok((providers, agents)) = result {
                this.update(cx, |this, cx| {
                    this.provider_settings = providers;
                    this.agents = agents;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Open an executable editor with the daemon's latest value.
    fn edit_provider_program(
        &mut self,
        provider: ginka_protocol::ProviderKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = self
            .provider_settings
            .iter()
            .find(|setting| setting.provider == provider)
            .and_then(|setting| setting.program.clone())
            .unwrap_or_default();
        let path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("settings.providers.path").to_string())
        });
        path.update(cx, |state, cx| state.set_value(value, window, cx));
        cx.subscribe(&path, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_provider_program(cx);
            }
        })
        .detach();
        path.read(cx).focus_handle(cx).focus(window, cx);
        self.provider_program = Some(ProviderProgramForm {
            provider,
            path,
            error: None,
            busy: false,
        });
        cx.notify();
    }

    /// Save or clear an executable override through the daemon's shared RPC.
    fn save_provider_program(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.provider_program.as_mut() else {
            return;
        };
        if form.busy {
            return;
        }
        let provider = form.provider;
        let request = ginka_ui::provider_settings::program_request(
            provider,
            form.path.read(cx).value().as_ref(),
        );
        form.busy = true;
        form.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    link.update_provider_settings(request).await?;
                    Ok::<_, String>((link.provider_settings().await, link.agents().await))
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((providers, agents)) => {
                        this.provider_settings = providers;
                        this.agents = agents;
                        if this.provider_program.as_ref().map(|form| form.provider)
                            == Some(provider)
                        {
                            this.provider_program = None;
                        }
                    }
                    Err(error) => {
                        if let Some(form) = this
                            .provider_program
                            .as_mut()
                            .filter(|form| form.provider == provider)
                        {
                            form.error = Some(error);
                            form.busy = false;
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run the vendor's sign-in for a login in the dock, pointed at the
    /// login's directory (`docs/accounts.md` §4).
    ///
    /// The daemon owns the terminal and re-probes the login when the command
    /// exits, so the chip changes on its own. Needs a workspace for the dock
    /// to belong to; on the home screen there is none, and the CLI's
    /// `ginka account login` is the way.
    fn sign_in(
        &mut self,
        account: ginka_protocol::AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sign_in(
            |workspace, rows, cols| ginka_protocol::Request::LoginAccount {
                id: account,
                workspace,
                rows,
                cols,
            },
            window,
            cx,
        );
    }

    /// Open the terminal a sign-in runs in, in the dock on screen.
    fn open_sign_in(
        &mut self,
        request: impl FnOnce(WorkspaceId, u16, u16) -> ginka_protocol::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        let (rows, cols) = self.dock_size();
        let link = self.link.clone();
        let request = request(workspace, rows, cols);
        self.terminal_focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { link.login(request).await })
                .await;
            let terminal = match opened {
                Ok(terminal) => terminal,
                Err(error) => {
                    this.update(cx, |this, cx| this.show_notice(error, cx)).ok();
                    return;
                }
            };
            this.update(cx, |this, cx| {
                let title = this.terminals.tabs().len() + 1;
                this.terminal_search = None;
                this.terminals
                    .open(terminal, format!("shell {title}"), rows, cols);
                this.resize_terminal(cx);
                this.persist();
                // Adopted straight afterwards so the tab takes the name
                // the daemon gave it, which says whose sign-in it is.
                this.adopt_terminals(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Confirm, then stop one of the dock's running shells.
    fn request_terminal_close(
        &mut self,
        terminal: ginka_protocol::TerminalId,
        cx: &mut Context<Self>,
    ) {
        let was_split = self.terminals.split_ids().is_some();
        match self.terminals.request_close(&terminal) {
            ginka_ui::terminal::CloseRequest::Confirm => cx.notify(),
            ginka_ui::terminal::CloseRequest::Close => {
                if self
                    .terminal_search
                    .as_ref()
                    .is_some_and(|search| search.terminal == terminal)
                {
                    self.terminal_search = None;
                }
                if was_split && self.terminals.split_ids().is_none() {
                    self.resize_terminal(cx);
                }
                self.persist();
                cx.notify();
                let link = self.link.clone();
                cx.background_spawn(async move { link.close_terminal(&terminal).await })
                    .detach();
            }
            ginka_ui::terminal::CloseRequest::Missing => {}
        }
    }

    /// Bring one of the dock's shells to the front.
    fn show_terminal(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let was_split = self.terminals.split_ids().is_some();
        self.terminal_search = None;
        self.terminals.focus(index);
        if was_split && self.terminals.split_ids().is_none() {
            self.resize_terminal(cx);
        }
        self.persist();
        self.terminal_focus.focus(window, cx);
        cx.notify();
    }

    /// Focus one pane of a split without collapsing the pair.
    fn focus_terminal(
        &mut self,
        terminal: &ginka_protocol::TerminalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.terminals.active_id().as_ref() != Some(terminal);
        if changed {
            self.terminal_search = None;
            self.terminals.focus_id(terminal);
            self.persist();
        }
        self.terminal_focus.focus(window, cx);
        if changed {
            cx.notify();
        }
    }

    /// Move keyboard input to the other visible terminal pane.
    fn focus_other_terminal_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminals.focus_other_pane() {
            self.terminal_search = None;
            self.persist();
            self.terminal_focus.focus(window, cx);
            cx.notify();
        }
    }

    /// Find the shells the daemon kept running in this workspace, and replay
    /// what they printed while this window was not looking.
    fn adopt_terminals(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        let link = self.link.clone();
        let requested_workspace = workspace.clone();
        cx.spawn(async move |this, cx| {
            let running = cx
                .background_spawn(async move { link.terminals(&requested_workspace).await })
                .await;
            let fresh = this
                .update(cx, |this, cx| {
                    if this.session.as_ref().map(|row| &row.workspace) != Some(&workspace) {
                        return Vec::new();
                    }
                    // Asked now rather than before the daemon was: at launch the
                    // window is laid out while it answers.
                    let (rows, cols) = this.dock_size();
                    let was_split = this.terminals.split_ids().is_some();
                    let fresh = this.terminals.adopt(&running, rows, cols);
                    let remembered = this
                        .settings
                        .workspace_layouts
                        .get(&workspace.0)
                        .map(|saved| (saved.terminal_split.clone(), saved.terminal_active.clone()))
                        .unwrap_or_default();
                    let active = remembered
                        .1
                        .as_ref()
                        .map(|id| ginka_protocol::TerminalId(id.clone()));
                    if let Some(split) = remembered.0.map(|ids| ids.map(ginka_protocol::TerminalId))
                    {
                        if !this.terminals.restore_split(split, active.as_ref())
                            && let Some(active) = active.as_ref()
                        {
                            this.terminals.focus_id(active);
                        }
                    } else if let Some(active) = active.as_ref() {
                        this.terminals.focus_id(active);
                    }
                    if (was_split && this.terminals.split_ids().is_none())
                        || (!was_split && this.terminals.split_ids().is_some())
                    {
                        this.resize_terminal(cx);
                    }
                    cx.notify();
                    fresh
                })
                .ok()
                .unwrap_or_default();
            for terminal in fresh {
                let Ok(link) = this.update(cx, |this, _| this.link.clone()) else {
                    return;
                };
                let asked = terminal.clone();
                let history = cx
                    .background_spawn(async move { link.terminal_history(&asked).await })
                    .await;
                if let Some((history, sizes)) = history {
                    this.update(cx, |this, cx| {
                        this.terminals.feed_replay(&terminal, &history, &sizes);
                        // `resize_terminal` compares screens with the dock,
                        // and an adopted screen already fits it.
                        if let Some((rows, cols)) = this.terminals.size_to_tell(&terminal, &sizes) {
                            let link = this.link.clone();
                            cx.background_spawn(async move {
                                link.resize_terminal(&terminal, rows, cols).await;
                            })
                            .detach();
                        }
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// How many rows and columns the terminals have room for where they are
    /// drawn now.
    fn dock_size(&self) -> (u16, u16) {
        self.terminal_grid(self.terminals.split_ids().is_some())
    }

    /// The same, for one pane of two when `split`.
    fn terminal_grid(&self, split: bool) -> (u16, u16) {
        let metrics = ginka_ui::terminal::GridMetrics {
            cell_width: self.terminal_cell,
            line_height: TERMINAL_LINE_HEIGHT,
            chrome: TERMINAL_CHROME,
            inset: TERMINAL_PADDING * 2.,
        };
        let (width, height) = match self.terminal_area.filter(|_| self.terminal_in_panel) {
            Some(area) => area,
            // As it was laid out, which in a short window is less than the
            // height the layout remembers.
            None => self.terminal_dock_area.unwrap_or((
                f32::from(TERMINAL_COLUMNS) * metrics.cell_width + metrics.inset,
                f32::from(self.layout.size(Panel::TerminalDock)),
            )),
        };
        ginka_ui::terminal::grid_for_area(width, height, metrics, split)
    }

    /// Send a keystroke to the shell.
    ///
    /// Translated here rather than passed as a key name, because a pty takes
    /// bytes: what a terminal *is* is a program reading the bytes a keyboard
    /// produced.
    fn type_into_terminal(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.terminal_selection = None;
        if event.keystroke.modifiers.shift
            && matches!(event.keystroke.key.as_str(), "pageup" | "pagedown")
        {
            let direction = if event.keystroke.key == "pageup" {
                1
            } else {
                -1
            };
            if let Some(screen) = self.terminals.active_mut().map(|tab| &mut tab.screen) {
                screen.scroll(direction * i32::from(screen.rows().saturating_sub(1).max(1)));
                cx.notify();
            }
            return;
        }
        let Some((terminal, data)) = self.terminals.active().and_then(|tab| {
            tab.screen
                .key_input(&event.keystroke)
                .map(|data| (tab.id.clone(), data))
        }) else {
            return;
        };
        self.send_to_terminal(terminal, data);
    }

    /// Put the placeholders of the fields that outlive a change of language in
    /// the one the window is now in. Fields made when something opens, like the
    /// palette's, read the language then.
    fn retranslate(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (field, key) in [
            (&self.sidebar_query, "sidebar.sessions.search"),
            (&self.model_query, "composer.model.search"),
            (&self.branch_query, "composer.branch.search"),
            (&self.side_input, "side_chat.placeholder"),
            (&self.quick_form.name, "settings.quick.name"),
            (&self.quick_form.body, "settings.quick.body"),
            (&self.price_form.model, "settings.prices.model"),
            (&self.price_form.input, "settings.prices.input"),
            (&self.price_form.output, "settings.prices.output"),
            (&self.cron_form.name, "settings.cron.name"),
            (&self.cron_form.schedule, "settings.cron.schedule"),
            (&self.cron_form.body, "settings.cron.body"),
            (&self.cron_form.precheck, "settings.cron.precheck"),
            (&self.mcp_form.name, "settings.mcp_servers.name"),
            (&self.mcp_form.target, "settings.mcp_servers.target"),
            (&self.mcp_form.key, "settings.mcp_servers.key"),
        ] {
            let text = rust_i18n::t!(key).to_string();
            field.update(cx, |field, cx| field.set_placeholder(text, window, cx));
        }
        let text = rust_i18n::t!("composer.placeholder").to_string();
        self.composer
            .update(cx, |field, cx| field.set_placeholder(text, window, cx));
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.retranslate(window, cx));
        self.notes
            .update(cx, |notes, cx| notes.retranslate(window, cx));
    }

    /// Queue what a terminal is to read behind everything typed before it.
    ///
    /// One queue and one task that empties it: a task per key has no order
    /// among its tasks, and a word typed quickly arrived with its letters
    /// swapped.
    fn send_to_terminal(&self, terminal: ginka_protocol::TerminalId, data: String) {
        // It only fails when the task has gone, which it does with the window.
        self.terminal_input.try_send((terminal, data)).ok();
    }

    /// Paste clipboard text using the active terminal's negotiated paste mode.
    fn paste_into_terminal(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx
            .read_from_clipboard()
            .and_then(|clipboard| clipboard.text())
        else {
            return;
        };
        let Some((terminal, data)) = self
            .terminals
            .active()
            .map(|tab| (tab.id.clone(), tab.screen.paste_input(&text)))
        else {
            return;
        };
        if data.is_empty() {
            return;
        }
        self.terminal_selection = None;
        cx.stop_propagation();
        self.send_to_terminal(terminal, data);
    }

    fn active_terminal_selection_text(&self) -> Option<String> {
        self.terminals.active().and_then(|tab| {
            self.terminal_selection
                .as_ref()
                .filter(|drag| drag.terminal == tab.id)
                .and_then(|drag| tab.screen.selection_text(drag.selection))
        })
    }

    fn quoteable_terminal_selection(&self) -> Option<String> {
        self.active_terminal_selection_text()
            .filter(|selection| !selection.trim().is_empty())
    }

    /// Copy the active selection, or the viewport when nothing is selected.
    fn copy_terminal_output(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.active_terminal_selection_text().or_else(|| {
            self.terminals
                .active()
                .map(|tab| tab.screen.text())
                .filter(|text| !text.is_empty())
        }) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Copy the last [`TERMINAL_CONTEXT_LINES`] lines of the active
    /// terminal, scrollback included — what explains the error on screen is
    /// usually what scrolled off it.
    fn copy_terminal_context(&self, cx: &mut Context<Self>) {
        if let Some(text) = self
            .terminals
            .active()
            .map(|tab| tab.screen.context_text(TERMINAL_CONTEXT_LINES))
            .filter(|text| !text.is_empty())
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Append the active terminal selection to the composer as a quote.
    fn quote_terminal_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(selection) = self.quoteable_terminal_selection() {
            self.quote_in_composer(&selection, window, cx);
        }
    }

    /// Translate a pointer position into the fixed terminal grid.
    fn terminal_point(
        &self,
        terminal: &ginka_protocol::TerminalId,
        position: Point<Pixels>,
    ) -> Option<ginka_ui::terminal::TerminalPoint> {
        let bounds = self.terminal_bounds.get(terminal)?;
        let tab = self
            .terminals
            .tabs()
            .iter()
            .find(|tab| &tab.id == terminal)?;
        let x = (position.x - bounds.origin.x - px(TERMINAL_PADDING)).max(px(0.));
        let y = (position.y - bounds.origin.y - px(4.)).max(px(0.));
        let column = (x.as_f32() / self.terminal_cell).floor() as usize;
        let row = (y.as_f32() / TERMINAL_LINE_HEIGHT).floor() as usize;
        Some(ginka_ui::terminal::TerminalPoint::new(
            row.min(tab.screen.rows() as usize - 1),
            column.min(tab.screen.cols() as usize - 1),
        ))
    }

    fn begin_terminal_selection(
        &mut self,
        terminal: &ginka_protocol::TerminalId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_terminal(terminal, window, cx);
        if let Some(point) = self.terminal_point(terminal, position) {
            self.terminal_selection = Some(TerminalDrag {
                terminal: terminal.clone(),
                selection: ginka_ui::terminal::TerminalSelection::new(point, point),
            });
            cx.notify();
        }
    }

    fn extend_terminal_selection(
        &mut self,
        terminal: &ginka_protocol::TerminalId,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let Some(point) = self.terminal_point(terminal, event.position) else {
            return;
        };
        if let Some(drag) = self
            .terminal_selection
            .as_mut()
            .filter(|drag| &drag.terminal == terminal)
            && drag.selection.head != point
        {
            drag.selection.head = point;
            cx.notify();
        }
    }

    fn on_copy_terminal_output(
        &mut self,
        _: &CopyTerminalOutput,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_terminal_output(cx);
    }

    /// Browse terminal history without sending wheel movement to the pty.
    fn scroll_terminal(
        &mut self,
        terminal: &ginka_protocol::TerminalId,
        event: &ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) {
        let pixels = f32::from(event.delta.pixel_delta(px(TERMINAL_LINE_HEIGHT)).y);
        if pixels == 0.0 {
            return;
        }
        self.terminal_selection = None;
        cx.stop_propagation();
        let lines =
            (pixels.abs() / TERMINAL_LINE_HEIGHT).ceil() as i32 * if pixels > 0.0 { 1 } else { -1 };
        if let Some(screen) = self
            .terminals
            .tabs_mut()
            .iter_mut()
            .find(|tab| &tab.id == terminal)
            .map(|tab| &mut tab.screen)
        {
            let before = screen.display_offset();
            screen.scroll(lines);
            if screen.display_offset() != before {
                cx.notify();
            }
        }
    }

    /// Jump from terminal history to the newest output.
    fn terminal_to_live(&mut self, cx: &mut Context<Self>) {
        if let Some(screen) = self.terminals.active_mut().map(|tab| &mut tab.screen) {
            screen.scroll_to_live();
            cx.notify();
        }
    }

    /// Open find-in-terminal for the shell in front.
    fn open_terminal_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminals.active_id() else {
            return;
        };
        if let Some(search) = self
            .terminal_search
            .as_ref()
            .filter(|search| search.terminal == terminal)
        {
            search.query.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("terminal.search.placeholder").to_string())
        });
        cx.subscribe(&query, |this, query, event: &InputEvent, cx| match event {
            InputEvent::Change => this.search_terminal(query.read(cx).value().to_string(), cx),
            InputEvent::PressEnter { shift, .. } => this.step_terminal_search(
                if *shift {
                    ginka_ui::search::Direction::Previous
                } else {
                    ginka_ui::search::Direction::Next
                },
                cx,
            ),
            _ => {}
        })
        .detach();
        query.read(cx).focus_handle(cx).focus(window, cx);
        self.terminal_search = Some(TerminalSearch {
            terminal,
            query,
            matches: Vec::new(),
            chosen: None,
        });
        cx.notify();
    }

    /// Recompute matches after the terminal query changes.
    fn search_terminal(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(terminal) = self
            .terminal_search
            .as_ref()
            .map(|search| search.terminal.clone())
        else {
            return;
        };
        let matches = self
            .terminals
            .tabs()
            .iter()
            .find(|tab| tab.id == terminal)
            .map(|tab| tab.screen.refresh_search(&query, None))
            .unwrap_or_default();
        let search = self
            .terminal_search
            .as_mut()
            .expect("the terminal search was read above");
        (search.matches, search.chosen) = matches;
        self.reveal_terminal_search();
        cx.notify();
    }

    /// Recompute an open terminal search after that shell prints more output.
    fn refresh_terminal_search(
        &mut self,
        terminal: &ginka_protocol::TerminalId,
        cx: &mut Context<Self>,
    ) {
        let Some((query, chosen)) = self
            .terminal_search
            .as_ref()
            .filter(|search| &search.terminal == terminal)
            .map(|search| (search.query.read(cx).value().to_string(), search.chosen))
        else {
            return;
        };
        let Some(results) = self
            .terminals
            .tabs()
            .iter()
            .find(|tab| &tab.id == terminal)
            .map(|tab| tab.screen.refresh_search(&query, chosen))
        else {
            return;
        };
        if let Some(search) = self.terminal_search.as_mut() {
            (search.matches, search.chosen) = results;
        }
    }

    /// Move to another terminal match, wrapping at either end.
    fn step_terminal_search(
        &mut self,
        direction: ginka_ui::search::Direction,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.terminal_search.as_mut() else {
            return;
        };
        search.chosen = ginka_ui::search::step(search.matches.len(), search.chosen, direction);
        self.reveal_terminal_search();
        cx.notify();
    }

    /// Put the selected terminal match inside the viewport.
    fn reveal_terminal_search(&mut self) {
        let Some((terminal, found)) = self.terminal_search.as_ref().and_then(|search| {
            search
                .chosen
                .and_then(|chosen| search.matches.get(chosen))
                .map(|found| (search.terminal.clone(), found.clone()))
        }) else {
            return;
        };
        if let Some(tab) = self
            .terminals
            .tabs_mut()
            .iter_mut()
            .find(|tab| tab.id == terminal)
        {
            tab.screen.reveal_search_match(&found);
        }
    }

    /// Close terminal find and return keyboard input to the shell.
    fn close_terminal_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_search = None;
        self.terminal_focus.focus(window, cx);
        cx.notify();
    }

    /// Leave a comment on a line of the diff.
    fn leave_comment(
        &mut self,
        path: String,
        line: Option<u32>,
        end_line: Option<u32>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let comments = cx
                .background_spawn(async move {
                    link.add_comment(&workspace, &path, line, end_line, text)
                        .await;
                    link.comments(&workspace).await
                })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_comments(comments, cx));
        })
        .detach();
    }

    /// Take a waiting comment back.
    fn remove_comment(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.repository_target(cx) else {
            return;
        };
        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let comments = cx
                .background_spawn(async move {
                    link.remove_comment(id).await;
                    link.comments(&workspace).await
                })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_comments(comments, cx));
        })
        .detach();
    }

    /// Send the waiting comments to the agent as one message.
    fn send_review(&mut self, cx: &mut Context<Self>) {
        let (Some(workspace), Some(session)) = (
            self.repository_target(cx),
            self.session.as_ref().and_then(|row| row.session.clone()),
        ) else {
            return;
        };
        // The agent is about to be given work, so the window should say so.
        self.submitted = true;
        cx.notify();

        let link = self.link.clone();
        let surfaces = self.surfaces.clone();
        cx.spawn(async move |_, cx| {
            let comments = cx
                .background_spawn(async move {
                    link.send_review(&workspace, &session).await;
                    link.comments(&workspace).await
                })
                .await;
            surfaces.update(cx, |surfaces, cx| surfaces.set_comments(comments, cx));
        })
        .detach();
    }

    /// Stop the agent working in the workspace on screen.
    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |_, cx| {
            cx.background_spawn(async move { link.cancel_session(&session).await })
                .await;
        })
        .detach();
    }

    /// Whether the workspace on screen has an agent working in it.
    ///
    /// Three sources, in order of how fresh they are: what this window just
    /// sent, what the daemon last pushed, and what the sidebar's last refresh
    /// said. The first is what makes the answer feel immediate.
    fn is_working(&self) -> bool {
        if self.submitted {
            return true;
        }
        match self.session_state {
            Some(state) => matches!(state, SessionState::Starting | SessionState::Running),
            None => self
                .session
                .as_ref()
                .is_some_and(|row| row.state == ginka_ui::workspace::AgentState::Working),
        }
    }

    /// Re-read the selected conversation's daemon-owned follow-up queue.
    fn refresh_queue(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            self.queued_messages.clear();
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let _ = pull_queue(&this, &link, session, cx).await;
        })
        .detach();
    }

    /// Re-read the shown workspace's open tickets.
    fn refresh_tickets(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            self.tickets.clear();
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let _ = pull_tickets(&this, &link, workspace, cx).await;
        })
        .detach();
    }

    /// Start a ticket in a new session and show it, the way a fork is shown.
    fn start_ticket(&mut self, ticket: String, cx: &mut Context<Self>) {
        if self.ticket_busy.is_some() {
            return;
        }
        self.ticket_busy = Some(ticket.clone());
        self.ticket_error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let requesting = link.clone();
            let result = cx
                .background_spawn(async move { requesting.start_ticket(ticket).await })
                .await;
            match result {
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.ticket_busy = None;
                        this.ticket_error = Some(error);
                        cx.notify();
                    })
                    .ok();
                }
                Ok(session) => {
                    this.update(cx, |this, cx| {
                        this.ticket_busy = None;
                        this.transcript = Transcript::new();
                        this.transcript_of = None;
                        this.transcript_search = None;
                        this.session_state = Some(session.state);
                        this.checkpoints.clear();
                        this.rewinding = None;
                        this.forking = None;
                        cx.notify();
                    })
                    .ok();
                    if let Ok(Some(showing)) = pull_rows(&this, &link, cx).await
                        && showing == session.id
                    {
                        let _ = pull_transcript(&this, &link, showing, cx).await;
                    }
                }
            }
        })
        .detach();
    }

    /// Decide against a ticket; the push that follows takes its card away.
    fn dismiss_ticket(&mut self, ticket: String, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.dismiss_ticket(ticket).await })
                .await;
            this.update(cx, |this, cx| {
                this.ticket_error = result.err();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Put one queued prompt in the composer without losing its normal draft.
    fn edit_queued_message(
        &mut self,
        id: u64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing_queued_message.is_none() {
            self.queue_edit_draft = Some(self.composer.read(cx).value().to_string());
        }
        self.editing_queued_message = Some(id);
        self.queue_error = None;
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Put a sent prompt in the composer to edit and run again.
    fn edit_prompt(&mut self, seq: u64, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_prompt.is_none() && self.editing_queued_message.is_none() {
            self.queue_edit_draft = Some(self.composer.read(cx).value().to_string());
        }
        self.editing_queued_message = None;
        self.editing_prompt = Some(seq);
        self.composer
            .update(cx, |state, cx| state.set_value(text, window, cx));
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Leave prompt editing and restore the draft it displaced.
    fn cancel_prompt_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.queue_edit_draft.take().unwrap_or_default();
        self.editing_prompt = None;
        self.composer
            .update(cx, |state, cx| state.set_value(draft, window, cx));
        cx.notify();
    }

    /// Run the conversation again from an edited prompt, and follow the new
    /// session it answers with.
    fn resend_edited(
        &mut self,
        session: SessionId,
        seq: u64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_prompt = None;
        let draft = self.queue_edit_draft.take().unwrap_or_default();
        self.composer
            .update(cx, |state, cx| state.set_value(draft, window, cx));
        self.submitted = true;
        self.follow_transcript();
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let edited = cx
                .background_spawn(async move { link.edit_prompt(&session, seq, text).await })
                .await;
            this.update(cx, |this, cx| {
                match edited {
                    Ok(session) => {
                        if let Some(row) = this.session.as_mut() {
                            row.session = Some(session.id.clone());
                        }
                        this.transcript = Transcript::new();
                        this.transcript_of = Some(session.id);
                        this.transcript_search = None;
                        this.session_state = Some(session.state);
                    }
                    Err(error) => {
                        this.submitted = false;
                        this.queue_error = Some(error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Leave queue editing and restore the draft it displaced.
    fn cancel_queued_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.queue_edit_draft.take().unwrap_or_default();
        self.editing_queued_message = None;
        self.queue_error = None;
        self.composer
            .update(cx, |state, cx| state.set_value(draft, window, cx));
        cx.notify();
    }

    /// Persist the queued prompt currently being edited.
    fn save_queued_edit(
        &mut self,
        session: SessionId,
        id: u64,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.edit_queued_message(&session, id, text).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        let draft = this.queue_edit_draft.take().unwrap_or_default();
                        this.editing_queued_message = None;
                        this.queue_error = None;
                        this.composer
                            .update(cx, |state, cx| state.set_value(draft, window, cx));
                    }
                    Err(error) => this.queue_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Remove one queued prompt.
    fn remove_queued_message(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.remove_queued_message(&session, id).await })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.queue_error = Some(error);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run one queue operation against the session on screen, keep its
    /// refusal where the panel shows it, and read the queue again.
    fn queue_op<F, Fut>(&mut self, op: F, cx: &mut Context<Self>)
    where
        F: FnOnce(Arc<DaemonLink>, SessionId) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(op(link, session)).await;
            this.update(cx, |this, cx| {
                this.queue_error = result.err();
                this.refresh_queue(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Move one queued prompt to a zero-based dispatch position.
    fn move_queued_message(&mut self, id: u64, index: u32, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { link.move_queued_message(&session, id, index).await },
                )
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    this.queue_error = Some(error);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ask the live transport to take one waiting prompt immediately.
    fn send_queued_message_now(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.send_queued_message_now(&session, id).await })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => this.queue_error = None,
                    Err(error) => this.queue_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Send what is in the composer.
    ///
    /// A chat that has no workspace yet — the home screen — gets one first,
    /// which is either the chosen project's checkout or a scratch worktree.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachment_busy {
            return;
        }
        let draft = self.composer.read(cx).value().trim().to_string();
        if let Some(id) = self.editing_queued_message
            && let Some(session) = self.session.as_ref().and_then(|row| row.session.clone())
        {
            self.save_queued_edit(session, id, draft, window, cx);
            return;
        }
        if let Some(seq) = self.editing_prompt
            && let Some(session) = self.session.as_ref().and_then(|row| row.session.clone())
        {
            if !draft.is_empty() {
                self.resend_edited(session, seq, draft, window, cx);
            }
            return;
        }
        if self.session_state == Some(SessionState::AwaitingInput)
            && !side_chat::is_aside(&draft)
            && let Some(session) = self.session.as_ref().and_then(|row| row.session.clone())
            && let Some(request_id) = self.transcript.open_request().map(str::to_string)
        {
            if draft.is_empty() {
                return;
            }
            self.respond_from_composer(session, request_id, draft, window, cx);
            return;
        }
        let references = self
            .attachments
            .iter()
            .map(|attachment| attachment.attachment.reference.as_str())
            .collect::<Vec<_>>();
        let Some(text) = ginka_ui::composer::submission(&draft, &references) else {
            return;
        };
        match self.session.clone() {
            Some(row) => self.send(row, text, window, cx),
            None => self.send_first(text, window, cx),
        }
    }

    /// Give a chat that has no workspace yet somewhere to run, then send.
    ///
    /// With a project chosen the chat runs in its checkout: a session there is
    /// what "a new chat in this project" is. With none it runs in a scratch
    /// worktree the daemon makes — a question that needs somewhere to work
    /// should not need a repository first.
    ///
    /// The composer is not cleared here. Nothing has been sent until there is
    /// a workspace, and a prompt cleared out of a box that then failed to go
    /// anywhere is a prompt the reader has to retype.
    fn send_first(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(name) = self.target_project.clone() {
            let Some(project) = self
                .projects
                .iter()
                .find(|project| project.name == name)
                .cloned()
            else {
                tracing::warn!(project = %name.0, "the chosen project is no longer registered");
                return;
            };
            let rows = self.sidebar.read(cx).rows().to_vec();
            let landed = workspace_for_new_chat(&rows, &project)
                .and_then(|workspace| rows.into_iter().find(|row| row.workspace == workspace));
            let Some(row) = landed else {
                // A project with no worktree at all. Cutting a branch behind a
                // prompt is not what the reader asked for, so the composer
                // keeps what they typed and the chip says why nothing moved.
                tracing::warn!(project = %name.0, "no workspace to start a chat in");
                return;
            };
            self.adopt(row.clone(), cx);
            self.send(row, text, window, cx);
            return;
        }

        // Somewhere to work is made for it. Said before the daemon answers,
        // because making a worktree is a round trip and a window that says
        // nothing for one reads as a window that dropped the prompt.
        self.submitted = true;
        self.follow_transcript();
        cx.notify();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let made = cx
                .background_spawn(async move { link.create_scratch().await })
                .await;
            let Some(summary) = made else {
                // Nothing was made, so nothing was sent: stop claiming to be
                // working and leave the prompt where the reader can send it
                // again.
                this.update(cx, |this, cx| {
                    this.submitted = false;
                    cx.notify();
                })
                .ok();
                return;
            };
            let row = SessionRow::from_summary(&summary, crate::daemon::now());
            this.update_in(cx, |this, window, cx| {
                this.adopt(row.clone(), cx);
                this.send(row, text, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Send `text` into a workspace.
    ///
    /// With a session already in it this is a follow-up, queued by the daemon
    /// if the agent is mid-turn. Without one — or after "new chat" — it starts
    /// an agent. Either way the box is cleared straight away: the prompt is
    /// the daemon's now, and leaving it behind invites sending it twice.
    fn send(&mut self, row: SessionRow, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.attachments.clear();
        self.image_markup = None;
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.suspend_browser(false, cx));
        self.queue_error = None;
        self.attachment_error = None;
        // The draft belonged to the prompt that has just been sent.
        {
            let link = self.link.clone();
            let workspace = row.workspace.clone();
            cx.background_spawn(async move { link.save_draft(&workspace, String::new()).await })
                .detach();
        }
        // Before the daemon has answered: the user pressed enter, and the
        // window saying nothing for a round trip reads as a window that
        // dropped it.
        let aside = side_chat::is_aside(&text) && row.session.is_some() && !self.start_fresh;
        if !aside {
            self.submitted = true;
            self.follow_transcript();
        }
        cx.notify();

        let link = self.link.clone();
        let agent = self
            .agent_to_start()
            .unwrap_or_else(|| row.agent_to_start(&self.agents, self.chosen_agent.as_deref()));
        let model = self.model_to_start();
        let (reasoning_effort, service_tier) = self.model_options_to_start();
        let access = Some(self.settings.recent_access());
        let account = self.account_to_start().map(|account| account.id.clone());
        let fresh = self.start_fresh;
        if self.starting_new_session() && self.settings.recent_agent.as_ref() != Some(&agent) {
            self.settings.recent_agent = Some(agent.clone());
            self.persist();
        }
        self.start_fresh = false;
        let queue = std::mem::take(&mut self.queue_next) && !aside;
        cx.spawn_in(window, async move |this, cx| {
            match row.session.clone().filter(|_| !fresh) {
                Some(session) if queue => {
                    let sending = link.clone();
                    let text = text.clone();
                    let queued = cx
                        .background_spawn(
                            async move { sending.queue_message(&session, text).await },
                        )
                        .await;
                    this.update(cx, |this, cx| {
                        this.submitted = false;
                        if let Err(error) = queued {
                            this.queue_error = Some(error);
                        }
                        this.refresh_queue(cx);
                        cx.notify();
                    })
                    .ok();
                }
                Some(session) => {
                    let sending = link.clone();
                    let prompt = text.clone();
                    let parent = session.clone();
                    let sent = cx
                        .background_spawn(
                            async move { sending.send_message(&session, prompt).await },
                        )
                        .await;
                    this.update_in(cx, |this, window, cx| {
                        let still_shown =
                            this.session.as_ref().and_then(|row| row.session.as_ref())
                                == Some(&parent);
                        match sent {
                            // An aside is read over the conversation it was
                            // asked from, which stays where it is.
                            Ok(Some(child)) if child.side_of.is_some() => {
                                if still_shown {
                                    this.open_side_chat(child, window, cx);
                                }
                            }
                            Ok(Some(child)) => {
                                if still_shown {
                                    if let Some(row) = this.session.as_mut() {
                                        row.select_session(&child);
                                    }
                                    this.workspace_sessions.push(child.clone());
                                    this.transcript = Transcript::new();
                                    this.transcript_of = Some(child.id.clone());
                                    this.transcript_search = None;
                                    this.session_state = Some(child.state);
                                    let link = this.link.clone();
                                    let child_id = child.id.clone();
                                    cx.spawn(async move |this, cx| {
                                        pull_transcript(&this, &link, child_id, cx).await.ok();
                                    })
                                    .detach();
                                    this.refresh_queue(cx);
                                }
                            }
                            Ok(None) => {}
                            Err(error) => {
                                this.submitted = false;
                                this.put_back(text, error, window, cx);
                            }
                        }
                        cx.notify();
                    })
                    .ok();
                }
                None => {
                    let workspace = row.workspace.clone();
                    let prompt = text.clone();
                    let started = cx
                        .background_spawn(async move {
                            link.start_session(SessionLaunch {
                                workspace,
                                agent,
                                prompt,
                                model,
                                reasoning_effort,
                                service_tier,
                                access,
                                account,
                            })
                            .await
                        })
                        .await;
                    // Adopt the new session immediately rather than waiting for
                    // the next tick: the user has just pressed enter and wants
                    // to see their prompt.
                    match started {
                        Ok(session) => {
                            this.update(cx, |this, cx| {
                                if let Some(row) = this.session.as_mut() {
                                    row.select_session(&session);
                                }
                                this.workspace_sessions.push(session.clone());
                                this.transcript = Transcript::new();
                                this.transcript_of = Some(session.id);
                                this.transcript_search = None;
                                this.session_state = Some(session.state);
                                cx.notify();
                            })
                            .ok();
                        }
                        // It never started; stop claiming it is working.
                        Err(error) => {
                            this.update_in(cx, |this, window, cx| {
                                this.submitted = false;
                                // Still a new conversation: sent again, it must
                                // not land in the one the workspace showed.
                                if fresh {
                                    this.start_fresh = true;
                                    this.forget_transcript();
                                }
                                this.put_back(text, error, window, cx);
                                cx.notify();
                            })
                            .ok();
                        }
                    }
                }
            }
        })
        .detach();
    }

    /// Say why a prompt was refused, and give it back to be sent again unless
    /// another has been begun.
    fn put_back(
        &mut self,
        text: String,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.queue_error = Some(error);
        if self.composer.read(cx).value().is_empty() {
            self.fill_composer(text, window, cx);
        }
    }

    fn toggle(&mut self, panel: Panel, cx: &mut Context<Self>) {
        if panel == Panel::Sidebar && self.is_popout() {
            return;
        }
        self.layout.toggle(panel);
        let opening = self.layout.is_open(panel);
        // A panel that fills the window and then closes leaves the window
        // empty; it gives the columns back as it goes.
        if panel == Panel::RightPanel && !opening {
            self.set_surfaces_maximized(false, cx);
        }
        self.panel_motion
            .start(panel, opening, std::time::Instant::now());
        if !opening {
            // Drawn while it fades; one more frame once it has gone takes it
            // out of the columns.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(ginka_ui::motion::PANEL + Duration::from_millis(16))
                    .await;
                this.update(cx, |_, cx| cx.notify()).ok();
            })
            .detach();
        }
        self.persist();
        // A dock that has just opened is one that has to find the shells the
        // daemon kept running while it was closed.
        if panel == Panel::TerminalDock && self.layout.is_open(panel) {
            self.adopt_terminals(cx);
        }
        cx.notify();
    }

    /// Let the right panel fill the window, or hand the other columns back.
    fn set_surfaces_maximized(&mut self, maximized: bool, cx: &mut Context<Self>) {
        let maximized = maximized && self.layout.is_open(Panel::RightPanel);
        if self.surfaces_maximized == maximized {
            return;
        }
        self.surfaces_maximized = maximized;
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.set_maximized(maximized, cx));
        cx.notify();
    }

    /// Write the layout back to `app.json`.
    ///
    /// Synchronous and immediate: the file is small and the write is atomic, and
    /// an arrangement that survives a crash is worth more than the microseconds.
    /// If this ever shows up in a profile, debounce it -- do not move it off the
    /// toggle, or the state stops matching what the user sees.
    fn persist(&mut self) {
        if let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) {
            self.layout
                .write_workspace_into(&workspace, &mut self.settings);
            self.write_terminal_arrangement(&workspace);
        } else {
            self.layout.write_into(&mut self.settings);
        }
        self.save_settings();
    }

    /// Tell the desktop a session moved (`ginka_ui::notify`). macOS only for
    /// now, through `osascript`; elsewhere the rule is kept and nothing is
    /// shown until a platform path is written.
    fn notify_desktop(
        &self,
        session: &SessionId,
        notable: ginka_ui::notify::Notable,
        cx: &mut Context<Self>,
    ) {
        let row = self
            .sidebar
            .read(cx)
            .rows()
            .iter()
            .find(|row| row.session.as_ref() == Some(session))
            .cloned();
        // A muted project stays quiet until its mute runs out.
        if let Some(row) = &row
            && ginka_ui::notify::muted(
                &self.settings.muted_projects,
                &row.origin,
                chrono::Utc::now().timestamp(),
            )
        {
            return;
        }
        let title = row
            .map(|row| row.title.to_string())
            .unwrap_or_else(|| "Ginka".to_string());
        let script = ginka_ui::notify::applescript_with_sound(
            &notable.heading(),
            &title,
            self.settings.notification_sounds.then(|| notable.sound()),
        );
        if cfg!(target_os = "macos") {
            cx.background_spawn(async move {
                if let Err(error) = std::process::Command::new("osascript")
                    .args(["-e", &script])
                    .output()
                {
                    tracing::warn!(%error, "could not post a notification");
                }
            })
            .detach();
        }
    }

    /// Run a change to a sidebar row through the daemon, then read the rows
    /// again: the daemon's listing is what the sidebar draws, so a pin or a
    /// rename shows once it is true rather than when it was asked for.
    fn after_row_change(
        &mut self,
        change: impl std::future::Future<Output = Result<(), String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx.background_spawn(change).await;
            if let Err(error) = outcome {
                tracing::warn!(%error, "the daemon refused a sidebar change");
                // In the daemon's words: a refused rename or delete that
                // only reached the log looks like a click that did nothing.
                this.update(cx, |this, cx| this.show_notice(error, cx)).ok();
            }
            pull_rows(&this, &link, cx).await.ok();
        })
        .detach();
    }

    /// Drop what is drawn of a conversation that is no longer here.
    fn forget_transcript(&mut self) {
        self.transcript = Transcript::new();
        self.transcript_of = None;
        self.transcript_search = None;
        self.session_state = None;
        self.follow_transcript();
    }

    /// Carry a conversation on in another workspace, made first when it is to
    /// have one of its own, and go there with it.
    fn move_session(
        &mut self,
        session: ginka_protocol::SessionId,
        from: WorkspaceId,
        to: ginka_ui::moving::MoveTo,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        use ginka_ui::moving::MoveTo;
        if matches!(to, MoveTo::New(_)) {
            self.show_notice(
                rust_i18n::t!("sidebar.worktree.creating", branch = branch).to_string(),
                cx,
            );
        }
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let moving = link.clone();
            let moved = cx
                .background_spawn(async move {
                    let workspace = match to {
                        MoveTo::Workspace(workspace) => workspace,
                        MoveTo::New(project) => {
                            moving.create_workspace(&project, branch).await?.id()
                        }
                    };
                    moving.move_session(&session, &workspace).await?;
                    Ok::<_, String>(workspace)
                })
                .await;
            pull_rows(&this, &link, cx).await.ok();
            this.update(cx, |this, cx| match moved {
                Ok(workspace) => {
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
                    this.show_notice(
                        rust_i18n::t!("sidebar.move.done", from = from).to_string(),
                        cx,
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, "the daemon refused to move a conversation");
                    this.show_notice(error, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Cut a worktree and open it, ready for its first message.
    ///
    /// Said before the daemon answers: a checkout takes as long as the
    /// repository is large, and its row appears only once it is done.
    fn create_worktree(
        &mut self,
        project: ProjectName,
        branch: String,
        on: Option<WorkspaceId>,
        cx: &mut Context<Self>,
    ) {
        self.show_notice(
            rust_i18n::t!("sidebar.worktree.creating", branch = branch).to_string(),
            cx,
        );
        let link = self.link.clone();
        let asked_from = self.session.as_ref().map(|row| row.workspace.clone());
        cx.spawn(async move |this, cx| {
            let creating = link.clone();
            let made = cx
                .background_spawn(async move {
                    match on {
                        Some(on) => creating.stack_workspace(on, branch).await,
                        None => creating.create_workspace(&project, branch).await,
                    }
                })
                .await;
            pull_rows(&this, &link, cx).await.ok();
            this.update(cx, |this, cx| match made {
                Ok(summary) => {
                    this.notice = None;
                    // Not if the reader has gone to another conversation
                    // meanwhile: the new row is in the list either way.
                    if this.session.as_ref().map(|row| &row.workspace) == asked_from.as_ref() {
                        let workspace = summary.id();
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
                    }
                    cx.notify();
                }
                Err(error) => {
                    tracing::warn!(%error, "the daemon refused a new worktree");
                    this.show_notice(error, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Show one of the places beside the projects. `docs/ui.md` §3.5–3.7.
    fn open_place(
        &mut self,
        place: crate::sidebar::Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::sidebar::Place;
        match place {
            Place::Notes => {
                let project = self.target_project.clone();
                self.notes
                    .update(cx, |notes, cx| notes.show_project(project, cx));
            }
            Place::Inbox =>
            {
                #[cfg(feature = "github")]
                if self.inbox.is_none() {
                    let inbox = cx.new(|cx| crate::inbox::Inbox::new(window, cx));
                    cx.subscribe(&inbox, |this, _, unread: &crate::inbox::InboxUnread, cx| {
                        let unread = unread.0;
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.set_inbox_unread(unread, cx));
                    })
                    .detach();
                    self.inbox = Some(inbox);
                }
            }
            Place::Settings => {
                self.hosts.update(cx, |hosts, cx| hosts.reload(cx));
                self.login_armed = None;
                self.refresh_mcp_servers(cx);
            }
            Place::Workspace | Place::Board => {}
        }
        let _ = window;
        cx.notify();
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_main_window(true, cx, |main, window, cx| {
            main.on_open_settings(&OpenSettings, window, cx)
        }) {
            return;
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_place(crate::sidebar::Place::Settings, cx)
        });
        self.open_place(crate::sidebar::Place::Settings, window, cx);
    }

    /// Add the server the settings form describes, through the vendor's CLI,
    /// then read the list again.
    fn add_mcp_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.mcp_form.name.read(cx).value().trim().to_string();
        let target = self.mcp_form.target.read(cx).value().trim().to_string();
        // A key typed before the form was turned to a CLI is not for it.
        let key = match self.mcp_form.provider == EVERY_AGENT {
            true => self.mcp_form.key.read(cx).value().to_string(),
            false => String::new(),
        };
        let target = ginka_ui::mcp_servers::target(&target, &key);
        let spec = ginka_protocol::model::McpServerSpec {
            name,
            provider: self.mcp_form.provider.to_string(),
            scope: self.mcp_form.scope,
            target,
        };
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        let link = self.link.clone();
        let form = &self.mcp_form;
        let fields = [&form.name, &form.target, &form.key].map(Entity::clone);
        cx.spawn_in(window, async move |this, cx| {
            let added = cx
                .background_spawn(async move { link.add_mcp_server(workspace, spec).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                match added {
                    Ok(()) => {
                        this.mcp_form.error = None;
                        for field in &fields {
                            field.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    }
                    Err(error) => this.mcp_form.error = Some(error),
                }
                this.refresh_mcp_servers(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Remove a listed server through the vendor's CLI — on the second
    /// click, since the first only arms it.
    fn remove_mcp_server(
        &mut self,
        server: &ginka_protocol::model::McpServerEntry,
        cx: &mut Context<Self>,
    ) {
        let key = (server.provider.clone(), server.name.clone(), server.scope);
        if self.mcp_form.removing.as_ref() != Some(&key) {
            self.mcp_form.removing = Some(key);
            cx.notify();
            return;
        }
        self.mcp_form.removing = None;
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        let link = self.link.clone();
        let (provider, name, scope) = key;
        cx.spawn(async move |this, cx| {
            let removed = cx
                .background_spawn(async move {
                    link.remove_mcp_server(workspace, provider, name, Some(scope))
                        .await
                })
                .await;
            this.update(cx, |this, cx| {
                this.mcp_form.error = removed.err();
                this.refresh_mcp_servers(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Ask the daemon to check npm for newer agent CLIs; the answer comes
    /// back as `AgentUpdatesChecked`.
    fn check_agent_updates(&mut self, cx: &mut Context<Self>) {
        self.checking_updates = true;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = cx
                .background_spawn(async move { link.check_agent_updates().await })
                .await;
            if asked.is_err() {
                this.update(cx, |this, cx| {
                    this.checking_updates = false;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Read the MCP servers every agent is handed and those the agent CLIs
    /// are configured with, for the
    /// settings page: the user's, and the workspace on screen's project's.
    fn refresh_mcp_servers(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        cx.spawn(async move |this, cx| {
            let servers = cx
                .background_spawn(async move { link.mcp_servers(workspace).await })
                .await;
            this.update(cx, |this, cx| {
                this.mcp_servers = servers;
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.refresh_daemon_toggles(cx);
    }

    /// Read the usage report again, for the models the reader chose.
    fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let models = self.surfaces.read(cx).usage_models();
        cx.spawn(async move |this, cx| {
            let usage = cx
                .background_spawn(async move { link.usage(30, models).await })
                .await;
            this.update(cx, |this, cx| {
                if let Some(usage) = usage {
                    this.surfaces
                        .update(cx, |surfaces, cx| surfaces.set_usage(usage, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Read the daemon's on/off settings for the settings page.
    fn refresh_daemon_toggles(&mut self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (json, approvals) = cx
                .background_spawn(
                    async move { (link.daemon_settings().await, link.approvals().await) },
                )
                .await;
            this.update(cx, |this, cx| {
                if let Ok(approvals) = approvals {
                    this.approvals = approvals;
                }
                this.daemon_toggles = ginka_ui::daemon_settings::toggles(&json);
                this.days_rules = ginka_ui::daemon_settings::days_rules(&json);
                this.model_prices = ginka_ui::daemon_settings::model_prices(&json);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Flip one of the daemon's settings, then read them back: what the page
    /// shows is what the daemon took, and a refusal says why.
    fn set_daemon_toggle(&mut self, key: &'static str, on: bool, cx: &mut Context<Self>) {
        self.set_daemon_setting(key, ginka_ui::daemon_settings::value(on), cx);
    }

    /// Change one of the daemon's settings to `value`, in JSON.
    fn set_daemon_setting(&mut self, key: &'static str, value: String, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let set = cx
                .background_spawn(async move { link.update_daemon_setting(key, value).await })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = set {
                    this.show_notice(error, cx);
                }
                this.refresh_daemon_toggles(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The settings page: appearance and language. `docs/ui.md` §3.7.
    fn settings_page(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let appearance = self.settings.appearance;
        let locale = self.settings.locale.clone();
        let quick_section = self.quick_settings(cx);
        let logins_section = self.logins_settings(cx);
        let added_models_section = self.added_models_settings(cx);
        let prices_section = self.prices_settings(cx);
        let approvals_section = self.approvals_settings(cx);
        let cron_section = self.cron_settings(cx);
        let mcp_form = self.mcp_add_form(cx);
        let choice = |id: String, label: String, on: bool| {
            chrome::segment(SharedString::from(id), label, on, cx)
        };
        let row = |first: bool, title: String, detail: String, control: AnyElement| {
            h_flex()
                .w_full()
                .py_3()
                .gap_4()
                .items_center()
                .when(!first, |this| {
                    this.border_t_1()
                        .border_color(tokens.colors().border_subtle)
                })
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(tokens.colors().text_primary)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(tokens.colors().text_muted)
                                .child(detail),
                        ),
                )
                .child(control)
        };
        let appearances = [
            (
                settings::Appearance::System,
                rust_i18n::t!("settings.appearance.system"),
            ),
            (
                settings::Appearance::Dark,
                rust_i18n::t!("settings.appearance.dark"),
            ),
            (
                settings::Appearance::Light,
                rust_i18n::t!("settings.appearance.light"),
            ),
        ];
        let locales: [(Option<&str>, String); 3] = [
            (None, rust_i18n::t!("settings.language.system").to_string()),
            (Some("en"), "English".to_string()),
            (Some("ja"), "日本語".to_string()),
        ];
        let appearance_control = chrome::segmented(cx)
            .children(appearances.into_iter().map(|(mode, label)| {
                choice(
                    format!("appearance:{mode:?}"),
                    label.to_string(),
                    appearance == mode,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_appearance(mode, window, cx);
                }))
            }))
            .into_any_element();
        // MonoCode's Settings → MCP: what Ginka hands to every agent, beside
        // what each agent CLI is configured with.
        let mcp_section = v_flex()
            .w_full()
            .py_2()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.mcp_servers.about").to_string()),
            )
            .when(self.mcp_servers.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(tokens.colors().text_muted)
                        .child(rust_i18n::t!("settings.mcp_servers.none").to_string()),
                )
            })
            .children(self.mcp_servers.iter().map(|server| {
                let scope = match server.scope {
                    ginka_protocol::model::McpScope::User => {
                        rust_i18n::t!("settings.mcp_servers.user").to_string()
                    }
                    ginka_protocol::model::McpScope::Project => {
                        rust_i18n::t!("settings.mcp_servers.project").to_string()
                    }
                    ginka_protocol::model::McpScope::Local => {
                        rust_i18n::t!("settings.mcp_servers.local").to_string()
                    }
                };
                h_flex()
                    .w_full()
                    .py_1()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .w(px(160.))
                            .text_size(px(12.5))
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(server.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .child(if server.provider == EVERY_AGENT {
                                rust_i18n::t!("settings.mcp_servers.every_agent").to_string()
                            } else {
                                format!("{} · {scope}", server.provider)
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .truncate()
                            .child(server.target.clone().unwrap_or_default()),
                    )
                    .child({
                        let armed = self.mcp_form.removing.as_ref()
                            == Some(&(server.provider.clone(), server.name.clone(), server.scope));
                        let server = server.clone();
                        Button::new(SharedString::from(format!(
                            "mcp-remove:{}:{}:{:?}",
                            server.provider, server.name, server.scope
                        )))
                        .ghost()
                        .compact()
                        .small()
                        .label(if armed {
                            rust_i18n::t!("settings.mcp_servers.remove_confirm").to_string()
                        } else {
                            rust_i18n::t!("settings.mcp_servers.remove").to_string()
                        })
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.remove_mcp_server(&server, cx)),
                        )
                    })
            }))
            .child(mcp_form);
        // One of the daemon's settings: what it is, what it does, its control.
        let daemon_row = |key: &str, control: AnyElement| {
            h_flex()
                .w_full()
                .py_2p5()
                .gap_4()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(tokens.colors().text_primary)
                                .child(rust_i18n::t!(format!("settings.daemon.{key}")).to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(tokens.colors().text_muted)
                                .child(
                                    rust_i18n::t!(format!("settings.daemon.{key}.help"))
                                        .to_string(),
                                ),
                        ),
                )
                .child(control)
        };
        // The daemon's own switches, the ones `ginka settings set` flips.
        let daemon_section = v_flex()
            .w_full()
            .py_2()
            .gap_1()
            .children(self.days_rules.iter().map(|rule| {
                let key = rule.key;
                let control = chrome::segmented(cx).children(rule.choices.iter().map(|&days| {
                    choice(
                        format!("daemon:{key}:{days}"),
                        if days == 0 {
                            rust_i18n::t!("settings.off").to_string()
                        } else {
                            rust_i18n::t!("settings.daemon.days", days = days).to_string()
                        },
                        rule.now == days,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_daemon_setting(key, days.to_string(), cx);
                    }))
                }));
                daemon_row(key, control.into_any_element())
            }))
            .children(self.daemon_toggles.iter().map(|&(key, on)| {
                let name = rust_i18n::t!(format!("settings.daemon.{key}")).to_string();
                let control = chrome::switch(format!("daemon:{key}"), name, on, cx).on_click(
                    cx.listener(move |this, on: &bool, _, cx| {
                        this.set_daemon_toggle(key, *on, cx);
                    }),
                );
                daemon_row(key, control.into_any_element())
            }));
        // An update check, on request only: the answer names the command, and
        // nothing is installed from here.
        let mut updates_check = Some(
            Button::new("check-agent-updates")
                .ghost()
                .compact()
                .small()
                .disabled(self.checking_updates)
                .label(if self.checking_updates {
                    rust_i18n::t!("settings.updates.checking").to_string()
                } else {
                    rust_i18n::t!("settings.updates.check").to_string()
                })
                .on_click(cx.listener(|this, _, _, cx| this.check_agent_updates(cx)))
                .into_any_element(),
        );
        let provider_section = v_flex()
            .w_full()
            .py_2()
            .children(self.agent_updates.as_ref().map(|updates| {
                let behind: Vec<String> = updates
                    .iter()
                    .filter(|update| update.update_available)
                    .map(|update| {
                        rust_i18n::t!(
                            "settings.updates.available",
                            agent = update.agent.clone(),
                            installed = update.installed.clone().unwrap_or_default(),
                            latest = update.latest.clone().unwrap_or_default(),
                            command = update.command.clone()
                        )
                        .to_string()
                    })
                    .collect();
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(tokens.colors().text_secondary)
                    .when(behind.is_empty(), |this| {
                        this.child(rust_i18n::t!("settings.updates.none").to_string())
                    })
                    .children(behind)
            }))
            .children(
                self.provider_settings
                    .iter()
                    .enumerate()
                    .map(|(at, setting)| {
                        let provider = setting.provider;
                        let name =
                            ginka_ui::workspace::Agent::name_of(provider.as_str()).to_string();
                        let control = chrome::switch(
                            format!("provider:{}", provider.as_str()),
                            name.clone(),
                            setting.enabled,
                            cx,
                        )
                        .on_click(cx.listener(
                            move |this, on: &bool, _, cx| {
                                this.set_provider_enabled(provider, *on, cx);
                            },
                        ));
                        let control =
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "provider-edit-{}",
                                        provider.as_str()
                                    )))
                                    .ghost()
                                    .compact()
                                    .label(rust_i18n::t!("settings.providers.edit").to_string())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_provider_program(provider, window, cx);
                                    })),
                                )
                                .child(control)
                                .into_any_element();
                        row(
                            at == 0 && self.agent_updates.is_none(),
                            name,
                            setting.program.clone().unwrap_or_else(|| {
                                rust_i18n::t!("settings.providers.auto").to_string()
                            }),
                            control,
                        )
                    }),
            )
            .children(self.provider_program.as_ref().map(|form| {
                let provider = form.provider;
                v_flex()
                    .w_full()
                    .gap_2()
                    .py_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(format!(
                                "{} · {}",
                                provider.as_str(),
                                rust_i18n::t!("settings.providers.path")
                            )),
                    )
                    .child(ginka_ui::field::input(&form.path).in_card())
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("provider-program-save")
                                    .compact()
                                    .disabled(form.busy)
                                    .label(rust_i18n::t!("settings.providers.save").to_string())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_provider_program(cx);
                                    })),
                            )
                            .child(
                                Button::new("provider-program-auto")
                                    .ghost()
                                    .compact()
                                    .disabled(form.busy)
                                    .label(rust_i18n::t!("settings.providers.clear").to_string())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(form) = &this.provider_program {
                                            form.path.update(cx, |state, cx| {
                                                state.set_value("", window, cx)
                                            });
                                        }
                                        this.save_provider_program(cx);
                                    })),
                            )
                            .child(
                                Button::new("provider-program-cancel")
                                    .ghost()
                                    .compact()
                                    .disabled(form.busy)
                                    .label(rust_i18n::t!("settings.providers.cancel").to_string())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.provider_program = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(form.error.clone().map(|error| {
                        div()
                            .text_xs()
                            .text_color(tokens.colors().status_error)
                            .child(error)
                    }))
            }));
        let notifying = self.settings.notifications;
        let notifications_control = chrome::switch(
            "notifications",
            rust_i18n::t!("settings.notifications").to_string(),
            notifying,
            cx,
        )
        .on_click(cx.listener(|this, on: &bool, _, cx| {
            this.settings.notifications = *on;
            this.save_settings();
            cx.notify();
        }))
        .into_any_element();
        let sounding = self.settings.notification_sounds;
        let sounds_control = chrome::switch(
            "sounds",
            rust_i18n::t!("settings.sounds").to_string(),
            sounding,
            cx,
        )
        .on_click(cx.listener(|this, on: &bool, _, cx| {
            this.settings.notification_sounds = *on;
            this.save_settings();
            cx.notify();
        }))
        .into_any_element();
        let shown = self.settings.steps;
        let steps_control = chrome::segmented(cx)
            .children(
                [
                    (settings::Steps::All, "settings.steps.all"),
                    (settings::Steps::Failed, "settings.steps.failed"),
                    (settings::Steps::Hidden, "settings.steps.hidden"),
                ]
                .into_iter()
                .map(|(steps, key)| {
                    choice(
                        format!("steps:{steps:?}"),
                        rust_i18n::t!(key).to_string(),
                        shown == steps,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.show_steps(steps, cx)))
                }),
            )
            .into_any_element();
        let drawing = self.settings.math;
        let math_control = chrome::switch(
            "math",
            rust_i18n::t!("settings.math").to_string(),
            drawing,
            cx,
        )
        .on_click(cx.listener(|this, on: &bool, _, cx| {
            this.settings.math = *on;
            this.save_settings();
            ginka_ui::math::set_drawn(*on);
            cx.notify();
        }))
        .into_any_element();
        let language_control = chrome::segmented(cx)
            .children(locales.into_iter().map(|(tag, label)| {
                let on = locale.as_deref() == tag;
                let tag = tag.map(str::to_string);
                choice(format!("locale:{tag:?}"), label, on).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.settings.locale = tag.clone();
                        this.save_settings();
                        let resolved = ginka_core::i18n::init(tag.as_deref());
                        rust_i18n::set_locale(&resolved);
                        this.retranslate(window, cx);
                        window.refresh();
                        cx.notify();
                    },
                ))
            }))
            .into_any_element();

        // One list for the cards and for the index beside them, so that neither
        // can name a section the other lacks.
        let sections: Vec<(&str, AnyElement)> = [
            (
                "settings.general",
                Some(
                    v_flex()
                        .w_full()
                        .child(row(
                            true,
                            rust_i18n::t!("settings.appearance").to_string(),
                            rust_i18n::t!("settings.appearance.note").to_string(),
                            appearance_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.language").to_string(),
                            rust_i18n::t!("settings.language.note").to_string(),
                            language_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.steps").to_string(),
                            rust_i18n::t!("settings.steps.note").to_string(),
                            steps_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.math").to_string(),
                            rust_i18n::t!("settings.math.note").to_string(),
                            math_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.notifications").to_string(),
                            rust_i18n::t!("settings.notifications.note").to_string(),
                            notifications_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.sounds").to_string(),
                            rust_i18n::t!("settings.sounds.note").to_string(),
                            sounds_control,
                        ))
                        .child(row(
                            false,
                            rust_i18n::t!("settings.version").to_string(),
                            self.paths.root().display().to_string(),
                            div()
                                .text_size(px(12.5))
                                .text_color(tokens.colors().text_secondary)
                                .child(env!("CARGO_PKG_VERSION"))
                                .into_any_element(),
                        ))
                        .into_any_element(),
                ),
            ),
            ("settings.quick", Some(quick_section.into_any_element())),
            (
                "settings.providers",
                Some(provider_section.into_any_element()),
            ),
            (
                "settings.registry",
                Some(self.registry.clone().into_any_element()),
            ),
            ("settings.logins", Some(logins_section.into_any_element())),
            (
                "settings.approvals",
                Some(approvals_section.into_any_element()),
            ),
            (
                "settings.added_models",
                added_models_section.map(IntoElement::into_any_element),
            ),
            ("settings.prices", Some(prices_section.into_any_element())),
            ("settings.daemon", Some(daemon_section.into_any_element())),
            ("settings.mcp_servers", Some(mcp_section.into_any_element())),
            (
                "settings.hosts",
                Some(self.hosts.clone().into_any_element()),
            ),
            ("settings.cron", Some(cron_section.into_any_element())),
        ]
        .into_iter()
        .filter_map(|(key, body)| Some((key, body?)))
        .collect();
        // The section the reader is in: the last one whose top has passed the
        // top of the column, or the last of all at the end of the scroll — or
        // the one just picked from the index.
        let scroll = &self.settings_scroll;
        let reading = if let Some(picked) = self.settings_picked {
            picked
        } else if scroll.max_offset().y > px(0.)
            && scroll.offset().y <= -scroll.max_offset().y + px(1.)
        {
            sections.len().saturating_sub(1)
        } else {
            scroll.top_item()
        };
        // Under this the cards need the width more than a way to jump.
        let centre = window.viewport_size().width
            - if self.layout.is_open(Panel::Sidebar) {
                self.layout.size(Panel::Sidebar)
            } else {
                px(0.)
            };
        let indexed = centre >= px(760.);
        // What a wide column leaves over goes half to each side, so the index
        // stays beside the cards it lists.
        let aside = ((centre - px(168. + 720. + 48.)) / 2.).max(px(16.));
        let index = v_flex()
            .id("settings-index")
            .w(px(168.) + aside)
            .flex_shrink_0()
            .py_5()
            .pl(aside)
            .gap_0p5()
            .children(sections.iter().enumerate().map(|(at, (key, _))| {
                let on = at == reading;
                div()
                    .id(SharedString::from(format!("settings-index:{key}")))
                    .tab_index(0)
                    .w_full()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(tokens.radius.control))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .text_size(px(12.5))
                    .text_color(if on {
                        tokens.colors().text_primary
                    } else {
                        tokens.colors().text_secondary
                    })
                    .when(on, |this| this.bg(tokens.colors().row_active()))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .focus_visible(|this| this.border_color(tokens.colors().accent.opacity(0.55)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.settings_scroll.scroll_to_top_of_item(at);
                        this.settings_picked = Some(at);
                        cx.notify();
                    }))
                    .truncate()
                    .child(rust_i18n::t!(*key).to_string())
            }));

        v_flex()
            .size_full()
            .child(
                h_flex()
                    .id("settings-header")
                    .h(HEADER_HEIGHT)
                    .flex_shrink_0()
                    .px_6()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tokens.colors().text_primary)
                            .child(rust_i18n::t!("nav.settings").to_string()),
                    ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .when(indexed, |this| this.child(index))
                    .child(
                        v_flex()
                            .id("settings-body")
                            .track_scroll(&self.settings_scroll)
                            .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                                this.settings_picked = None;
                                cx.notify();
                            }))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .px_6()
                            .py_5()
                            .gap_4()
                            .when(!indexed, |this| this.items_center())
                            .children(sections.into_iter().map(|(key, body)| {
                                let action = (key == "settings.providers")
                                    .then(|| updates_check.take())
                                    .flatten();
                                chrome::section(rust_i18n::t!(key).to_string(), action, body, cx)
                                    .flex_shrink_0()
                                    .w_full()
                                    .max_w(px(720.))
                            })),
                    ),
            )
    }

    /// The form under the MCP server list: every agent or one CLI, which
    /// scope, a name and a URL or command line. A key can only be given to a
    /// server for every agent: a CLI would be told it on its command line.
    fn mcp_add_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let chip = |id: String, label: String, on: bool| {
            chrome::segment(SharedString::from(id), label, on, cx)
        };
        use ginka_protocol::model::McpScope;
        let scopes: &[McpScope] = match self.mcp_form.provider {
            EVERY_AGENT => &[],
            "codex" => &[McpScope::User],
            _ => &[McpScope::User, McpScope::Project, McpScope::Local],
        };
        let takes_key = self.mcp_form.provider == EVERY_AGENT
            && ginka_ui::mcp_servers::is_url(&self.mcp_form.target.read(cx).value());
        v_flex()
            .w_full()
            .pt_2()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        chrome::segmented(cx).children(
                            [EVERY_AGENT, "claude", "codex"]
                                .into_iter()
                                .map(|provider| {
                                    chip(
                                        format!("mcp-provider:{provider}"),
                                        match provider {
                                            EVERY_AGENT => {
                                                rust_i18n::t!("settings.mcp_servers.every_agent")
                                                    .to_string()
                                            }
                                            cli => cli.to_string(),
                                        },
                                        self.mcp_form.provider == provider,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.mcp_form.provider = provider;
                                            if provider != "claude" {
                                                this.mcp_form.scope = McpScope::User;
                                            }
                                            cx.notify();
                                        },
                                    ))
                                }),
                        ),
                    )
                    .when(!scopes.is_empty(), |this| {
                        this.child(chrome::segmented(cx).children(scopes.iter().map(|scope| {
                            let scope = *scope;
                            let label = match scope {
                                McpScope::User => rust_i18n::t!("settings.mcp_servers.user"),
                                McpScope::Project => rust_i18n::t!("settings.mcp_servers.project"),
                                McpScope::Local => rust_i18n::t!("settings.mcp_servers.local"),
                            }
                            .to_string();
                            chip(
                                format!("mcp-scope:{scope:?}"),
                                label,
                                self.mcp_form.scope == scope,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.mcp_form.scope = scope;
                                    cx.notify();
                                },
                            ))
                        })))
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        div()
                            .w(px(160.))
                            .child(ginka_ui::field::input(&self.mcp_form.name).in_card()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ginka_ui::field::input(&self.mcp_form.target).in_card()),
                    )
                    .child(
                        Button::new("mcp-add")
                            .outline()
                            .compact()
                            .small()
                            .label(rust_i18n::t!("settings.mcp_servers.add").to_string())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_mcp_server(window, cx)),
                            ),
                    ),
            )
            .when(takes_key, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .w(px(260.))
                                .child(ginka_ui::field::input(&self.mcp_form.key).in_card()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(tokens.colors().text_muted)
                                .child(rust_i18n::t!("settings.mcp_servers.key.about").to_string()),
                        ),
                )
            })
            .children(self.mcp_form.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
            .into_any_element()
    }

    /// The settings page's quick commands: the project's and the global ones,
    /// each removable, and a form for a new one (`docs/ui.md` §3.7).
    fn quick_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let shell = self.quick_form.kind == ginka_protocol::model::QuickCommandKind::Shell;
        let project_only = self.quick_form.project_only;
        let project = self.target_project.clone();
        let chip = |id: &'static str, label: String, on: bool| chrome::segment(id, label, on, cx);
        let rows: Vec<AnyElement> = self
            .quick_commands
            .iter()
            .map(|command| {
                let id = command.id.clone();
                h_flex()
                    .w_full()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .w(px(60.))
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(command.kind.as_str()),
                    )
                    .child(
                        div()
                            .w(px(140.))
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(command.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(cx.theme_mono_font())
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .truncate()
                            .child(command.body.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(
                                command
                                    .project
                                    .as_ref()
                                    .map(|project| project.0.clone())
                                    .unwrap_or_else(|| {
                                        rust_i18n::t!("settings.quick.everywhere").to_string()
                                    }),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("quick-remove-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("notes.remove").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let link = this.link.clone();
                                let id = id.clone();
                                cx.spawn(async move |this, cx| {
                                    cx.background_spawn(async move {
                                        link.remove_quick_command(id).await
                                    })
                                    .await;
                                    this.update(cx, |this, cx| this.refresh_quick_commands(cx))
                                        .ok();
                                })
                                .detach();
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .py_2()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.quick.note").to_string()),
            )
            .children(rows)
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .gap_2()
                    .items_center()
                    .child(
                        chrome::segmented(cx)
                            .child(
                                chip(
                                    "quick-kind-shell",
                                    rust_i18n::t!("settings.quick.shell").to_string(),
                                    shell,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.quick_form.kind =
                                            ginka_protocol::model::QuickCommandKind::Shell;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                chip(
                                    "quick-kind-prompt",
                                    rust_i18n::t!("settings.quick.prompt").to_string(),
                                    !shell,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.quick_form.kind =
                                            ginka_protocol::model::QuickCommandKind::Prompt;
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
                    .child(
                        chrome::segmented(cx)
                            .children(project.map(|project| {
                                let label =
                                    self.sidebar.read(cx).project_title(&project.0).to_string();
                                chip("quick-scope-project", label, project_only).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.quick_form.project_only = true;
                                        cx.notify();
                                    }),
                                )
                            }))
                            .child(
                                chip(
                                    "quick-scope-global",
                                    rust_i18n::t!("settings.quick.everywhere").to_string(),
                                    !project_only || self.target_project.is_none(),
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.quick_form.project_only = false;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(160.))
                            .child(ginka_ui::field::input(&self.quick_form.name).in_card()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ginka_ui::field::input(&self.quick_form.body).in_card()),
                    )
                    .child(
                        Button::new("quick-save")
                            .outline()
                            .small()
                            .compact()
                            .label(rust_i18n::t!("settings.quick.add").to_string())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_quick_form(window, cx)),
                            ),
                    ),
            )
            .children(self.quick_form.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
            .into_any_element()
    }

    /// Scheduled prompts and commands for the project on screen: what each
    /// runs, when it next fires, how it last went, and the way to switch it
    /// off, run it now or forget it.
    fn cron_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let now = chrono::Utc::now().timestamp();
        let chat = self.cron_form.chat;
        let selected_workspace = self.cron_form.workspace.clone();
        let workspace_choices: Vec<_> = self
            .sidebar
            .read(cx)
            .rows()
            .iter()
            .filter(|row| {
                self.target_project
                    .as_ref()
                    .is_some_and(|project| project.0 == row.origin)
                    && (!row.archived || selected_workspace.as_ref() == Some(&row.workspace))
            })
            .map(|row| row.workspace.clone())
            .collect();
        let chip = |id: &'static str, label: String, on: bool| chrome::segment(id, label, on, cx);
        let rows: Vec<AnyElement> = self
            .cron_jobs
            .iter()
            .map(|job| {
                let id = job.id;
                let toggled = job.clone();
                let edited = job.clone();
                let done = ginka_core::cron::is_completed(job);
                let when = match job.next_run_at {
                    Some(at) => rust_i18n::t!(
                        "settings.cron.next",
                        when = ginka_ui::workspace::relative_age(at, now)
                    )
                    .to_string(),
                    None if done => rust_i18n::t!("settings.cron.done").to_string(),
                    None => rust_i18n::t!("settings.cron.off").to_string(),
                };
                let last = job
                    .last_run
                    .as_ref()
                    .map(|run| run.outcome.as_str().to_string())
                    .unwrap_or_default();
                let history = self
                    .cron_history
                    .as_ref()
                    .filter(|(open, _)| *open == id)
                    .map(|(_, runs)| runs.clone());
                let history_open = history.is_some();
                let scope = job.workspace.as_ref().map_or_else(
                    || rust_i18n::t!("settings.cron.project_checkout").to_string(),
                    |workspace| workspace.0.clone(),
                );
                let row = h_flex()
                    .w_full()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .w(px(110.))
                            .font_family(cx.theme_mono_font())
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .truncate()
                            .child(job.schedule.clone()),
                    )
                    .child(
                        div()
                            .w(px(140.))
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(job.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .truncate()
                            .child(format!("{} · {} · {}", job.via.as_str(), scope, job.body)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(format!("{when}  {last}")),
                    )
                    .when(!done, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("cron-toggle-{id}")))
                                .ghost()
                                .compact()
                                .label(if job.enabled {
                                    rust_i18n::t!("settings.cron.pause").to_string()
                                } else {
                                    rust_i18n::t!("settings.cron.resume").to_string()
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toggle_cron_job(toggled.clone(), window, cx)
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("cron-edit-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("settings.cron.edit").to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_cron_job(edited.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("cron-run-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("settings.cron.run").to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let link = this.link.clone();
                                this.cron_request(
                                    async move { link.run_cron_job(id).await },
                                    false,
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("cron-history-{id}")))
                            .ghost()
                            .compact()
                            .selected(history_open)
                            .label(rust_i18n::t!("settings.cron.history").to_string())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_cron_history(id, cx)),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("cron-remove-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("notes.remove").to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let link = this.link.clone();
                                this.cron_request(
                                    async move {
                                        link.remove_cron_job(id).await;
                                        Ok(())
                                    },
                                    false,
                                    window,
                                    cx,
                                )
                            })),
                    );
                v_flex()
                    .w_full()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(row)
                    .children(history.map(|runs| {
                        v_flex()
                            .w_full()
                            .pl(px(110.))
                            .pb_1p5()
                            .gap_0p5()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .when(runs.is_empty(), |this| {
                                this.child(rust_i18n::t!("settings.cron.no_runs").to_string())
                            })
                            .children(runs.iter().map(|run| {
                                div()
                                    .w_full()
                                    .truncate()
                                    .when(
                                        run.outcome == ginka_protocol::model::CronOutcome::Failed,
                                        |this| this.text_color(tokens.colors().status_error),
                                    )
                                    .child(ginka_ui::scheduled::run_line(run, now))
                            }))
                    }))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .w_full()
            .py_2()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.cron.note").to_string()),
            )
            .children(rows)
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .gap_2()
                    .flex_wrap()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("settings.cron.scope").to_string()),
                    )
                    .child({
                        // A project can have any number of worktrees, so they
                        // are a menu rather than a button each.
                        let shell = cx.entity();
                        let checkout = rust_i18n::t!("settings.cron.project_checkout").to_string();
                        Button::new("cron-scope")
                            .ghost()
                            .compact()
                            .label(
                                selected_workspace
                                    .as_ref()
                                    .map_or_else(|| checkout.clone(), |row| row.0.clone()),
                            )
                            .dropdown_caret(true)
                            .dropdown_menu(move |menu, _, _| {
                                std::iter::once(None)
                                    .chain(workspace_choices.iter().cloned().map(Some))
                                    .fold(menu.scrollable(true).max_h(px(320.)), |menu, choice| {
                                        let shell = shell.clone();
                                        let label = choice
                                            .as_ref()
                                            .map_or_else(|| checkout.clone(), |row| row.0.clone());
                                        menu.item(
                                            PopupMenuItem::new(label)
                                                .checked(choice == selected_workspace)
                                                .on_click(move |_, _, cx| {
                                                    let choice = choice.clone();
                                                    shell.update(cx, |this, cx| {
                                                        this.cron_form.workspace = choice;
                                                        cx.notify();
                                                    })
                                                }),
                                        )
                                    })
                            })
                    }),
            )
            .child(
                h_flex().w_full().gap_2().items_center().child(
                    chrome::segmented(cx)
                        .child(
                            chip(
                                "cron-via-terminal",
                                rust_i18n::t!("settings.quick.shell").to_string(),
                                !chat,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cron_form.chat = false;
                                cx.notify();
                            })),
                        )
                        .child(
                            chip(
                                "cron-via-chat",
                                rust_i18n::t!("settings.quick.prompt").to_string(),
                                chat,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cron_form.chat = true;
                                cx.notify();
                            })),
                        ),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(140.))
                            .child(ginka_ui::field::input(&self.cron_form.name).in_card()),
                    )
                    .child(
                        div()
                            .w(px(130.))
                            .child(ginka_ui::field::input(&self.cron_form.schedule).in_card()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ginka_ui::field::input(&self.cron_form.body).in_card()),
                    )
                    .child(
                        Button::new("cron-save")
                            .outline()
                            .small()
                            .compact()
                            .label(if self.cron_form.editing.is_some() {
                                rust_i18n::t!("settings.cron.save").to_string()
                            } else {
                                rust_i18n::t!("settings.quick.add").to_string()
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_cron_form(window, cx)),
                            ),
                    )
                    .when(self.cron_form.editing.is_some(), |this| {
                        this.child(
                            Button::new("cron-cancel-edit")
                                .ghost()
                                .compact()
                                .label(rust_i18n::t!("settings.cron.cancel").to_string())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel_cron_edit(window, cx)
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("settings.cron.precheck_label").to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ginka_ui::field::input(&self.cron_form.precheck).in_card()),
                    ),
            )
            .children(self.cron_form.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
            .into_any_element()
    }

    /// The agents board: every workspace's agent by what it needs from the
    /// reader, across projects (`ginka_ui::board`, Orca's dashboard). A card
    /// opens its conversation.
    fn agents_board(&self, cx: &mut Context<Self>) -> AnyElement {
        use ginka_ui::board::columns;
        let tokens = Tokens::global(cx).clone();
        let project = self
            .board_one_project
            .then(|| {
                self.target_project
                    .as_ref()
                    .map(|project| project.0.clone())
            })
            .flatten();
        let rows = self.sidebar.read(cx).shared_rows();
        let grouped = columns(&rows, project.as_deref());
        let scope = |id: &'static str, label: String, on: bool, one: bool| {
            chrome::segment(id, label, on, cx).on_click(cx.listener(move |this, _, _, cx| {
                this.board_one_project = one;
                cx.notify();
            }))
        };
        let scopes = self.target_project.as_ref().map(|target| {
            let label = self.sidebar.read(cx).project_title(&target.0).to_string();
            chrome::segmented(cx)
                .child(scope(
                    "board-all",
                    rust_i18n::t!("board.all_projects").to_string(),
                    project.is_none(),
                    false,
                ))
                .child(scope("board-one", label, project.is_some(), true))
        });
        let header = h_flex()
            .w_full()
            .px_4()
            .h(ginka_ui::layout::HEADER_HEIGHT)
            .flex_shrink_0()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(tokens.colors().text_primary)
                    .child(rust_i18n::t!("nav.board").to_string()),
            )
            .children(scopes);

        let lanes = grouped.into_iter().map(|(column, members)| {
            let count = members.len();
            let cards: Vec<AnyElement> = members
                .into_iter()
                .map(|row| self.board_card(column, row, cx))
                .collect();
            let empty = cards.is_empty();
            // A lane is as tall as what is in it, and scrolls past the window.
            chrome::tray(cx)
                .flex_1()
                .min_w_0()
                .max_h_full()
                .child(
                    chrome::tray_head(rust_i18n::t!(column.label_key()).to_string(), cx)
                        .child(chrome::count(count, cx)),
                )
                .child(
                    v_flex()
                        .id(SharedString::from(format!("board-lane:{column:?}")))
                        .flex_1()
                        .min_h_0()
                        .gap(px(chrome::TRAY_INSET))
                        .overflow_y_scroll()
                        // Room for the cards' own hairlines, which are drawn
                        // just outside them and would be cut off here.
                        .p(px(1.))
                        .when(empty, |this| {
                            this.child(
                                div()
                                    .px(px(10.))
                                    .pb_3()
                                    .text_xs()
                                    .text_color(tokens.colors().text_muted)
                                    .child(rust_i18n::t!("board.empty").to_string()),
                            )
                        })
                        .children(cards),
                )
        });

        v_flex()
            .size_full()
            .bg(tokens.colors().bg_window)
            .child(header)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pb_4()
                    .gap_3()
                    .items_start()
                    .children(lanes),
            )
            .into_any_element()
    }

    /// One agent on the board: who, where, and what it last said about its
    /// work. The column already says what it needs.
    fn board_card(
        &self,
        column: ginka_ui::board::Column,
        row: &ginka_ui::workspace::SessionRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let workspace = row.workspace.clone();
        let attention = column == ginka_ui::board::Column::NeedsYou;
        let project = self.sidebar.read(cx).project_title(&row.origin);
        // The column says that it needs the reader; the card says why.
        let state = if attention {
            Some(home::Reason::of(row).label())
        } else {
            row.state.label().map(|label| label.to_string())
        };
        let tone = match column {
            ginka_ui::board::Column::NeedsYou => reason_tone(home::Reason::of(row)),
            ginka_ui::board::Column::Working => Tone::Working,
            _ => Tone::Quiet,
        };
        chrome::card(cx)
            .id(SharedString::from(format!(
                "board-card:{}",
                row.workspace.0
            )))
            .flex_shrink_0()
            .p_3()
            .gap_2p5()
            .cursor_pointer()
            .hover(|this| this.bg(tokens.colors().surface_hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
                cx.notify();
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(chrome::project_mark(&row.origin, &project, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(row.title.clone()),
                    )
                    .when(row.queued > 0, |this| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(tokens.colors().text_secondary)
                                .child(
                                    rust_i18n::t!("sidebar.queued", count = row.queued).to_string(),
                                ),
                        )
                    }),
            )
            .children(row.status_note.clone().map(|note| {
                div()
                    .text_xs()
                    .italic()
                    .text_color(tokens.colors().text_secondary)
                    .truncate()
                    .child(note)
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .items_center()
                    .text_xs()
                    .children(state.map(|state| chrome::pill(state, tone, cx).mr_1()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(tokens.colors().text_muted)
                            .child(format!("{project} · {}", row.age)),
                    )
                    .child(
                        row.agent.logo().size(px(13.)).text_color(
                            row.agent
                                .brand_color()
                                .unwrap_or(tokens.colors().text_secondary),
                        ),
                    ),
            )
            .into_any_element()
    }

    /// The Inbox: the GitHub client when it is built in, and how to build it
    /// in when it is not.
    fn inbox_view(&self, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(feature = "github")]
        {
            let _ = cx;
            match &self.inbox {
                Some(inbox) => inbox.clone().into_any_element(),
                None => div().into_any_element(),
            }
        }
        #[cfg(not(feature = "github"))]
        {
            crate::inbox::unavailable(cx).into_any_element()
        }
    }

    fn save_settings(&self) {
        // The main window keeps the file, and is told what it should know
        // (`popout`).
        if self.is_popout() {
            return;
        }
        if let Err(error) = settings::save(&self.paths.app_settings(), &self.settings) {
            tracing::warn!(%error, "could not persist the panel layout");
        }
    }

    /// Capture the workspace-owned panels and selected surface before leaving.
    fn remember_workspace_view(&mut self, cx: &App) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        self.layout
            .write_workspace_into(&workspace, &mut self.settings);
        let surfaces = self.surfaces.read(cx);
        if let Some(saved) = self.settings.workspace_layouts.get_mut(&workspace.0) {
            saved.active_surface = surfaces
                .open_surface()
                .map(|surface| surface.key().to_string());
            saved.surface_dock = surfaces.arrangement();
        }
        self.write_terminal_arrangement(&workspace);
    }

    /// Store terminal ids as restorable view state, never as process ownership.
    fn write_terminal_arrangement(&mut self, workspace: &WorkspaceId) {
        let split = self.terminals.split_ids().map(|ids| ids.map(|id| id.0));
        let active = self.terminals.active_id().map(|id| id.0);
        if let Some(saved) = self.settings.workspace_layouts.get_mut(&workspace.0) {
            saved.terminal_split = split;
            saved.terminal_active = active;
        }
    }

    /// Read what the surfaces a workspace came back with are to show. One that
    /// is opened asks for itself; one that was already open is not opened
    /// again, and said the workspace had nothing in it.
    fn load_restored_surfaces(&mut self, cx: &mut Context<Self>) {
        use ginka_ui::surface::Surface;
        if self.surfaces.read(cx).shows(Surface::Files) {
            self.find_files(String::new(), cx);
        }
        if self.surfaces.read(cx).shows(Surface::Skills) {
            self.refresh_skills(cx);
        }
    }

    /// Restore the panels and selected surface belonging to the new workspace.
    fn restore_workspace_view(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
        self.layout = Layout::for_workspace(&self.settings, Some(workspace));
        let saved = self.settings.workspace_layouts.get(&workspace.0);
        let selected = saved
            .and_then(|saved| saved.active_surface.as_deref())
            .and_then(ginka_ui::surface::Surface::from_key);
        let dock = ginka_ui::dock::SurfaceDock::restore(
            saved.and_then(|saved| saved.surface_dock.as_ref()),
            selected,
        );
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.restore_dock(dock, cx));
        self.follow_terminal_placement(cx);
    }

    /// Remember which surfaces are open and how they are arranged.
    fn persist_surfaces(&mut self, cx: &App) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        self.layout
            .write_workspace_into(&workspace, &mut self.settings);
        let surfaces = self.surfaces.read(cx);
        if let Some(saved) = self.settings.workspace_layouts.get_mut(&workspace.0) {
            saved.active_surface = surfaces
                .open_surface()
                .map(|surface| surface.key().to_string());
            saved.surface_dock = surfaces.arrangement();
        }
        self.save_settings();
    }

    /// Store the sizes a divider drag produced.
    ///
    /// The slot map comes from the layout, not from a fixed index: with the
    /// sidebar closed, index 0 is the centre column.
    /// Tell the shell how big its window is now.
    ///
    /// The pty has to be told separately from the screen: the shell learns its
    /// size from the pty, and a full-screen program laying out for the wrong
    /// one is the visible symptom of forgetting.
    fn resize_terminal(&mut self, cx: &mut Context<Self>) {
        let (rows, cols) = self.dock_size();
        // Every shell, not only the one in front: a tab brought forward after
        // the dock was resized would otherwise be laid out for the old size.
        let stale: Vec<ginka_protocol::TerminalId> = self
            .terminals
            .tabs()
            .iter()
            .filter(|tab| tab.screen.rows() != rows || tab.screen.cols() != cols)
            .map(|tab| tab.id.clone())
            .collect();
        if stale.is_empty() {
            return;
        }
        for tab in self.terminals.tabs_mut() {
            tab.screen.resize(rows, cols);
        }
        let link = self.link.clone();
        cx.background_spawn(async move {
            for terminal in stale {
                link.resize_terminal(&terminal, rows, cols).await;
            }
        })
        .detach();
        cx.notify();
    }

    fn record_resize(
        &mut self,
        slots: Vec<Option<Panel>>,
        state: &Entity<ResizableState>,
        cx: &mut Context<Self>,
    ) {
        let sizes = state.read(cx).sizes().clone();
        self.layout.record_sizes(&slots, &sizes);
        self.persist();
        // A dock that changed height is a shell with a different number of
        // lines to draw into.
        self.resize_terminal(cx);
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle(Panel::Sidebar, cx);
    }

    fn on_conversation_alone(
        &mut self,
        _: &ConversationAlone,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_conversation_alone(cx);
    }

    fn on_toggle_right_panel(
        &mut self,
        _: &ToggleRightPanel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle(Panel::RightPanel, cx);
    }

    fn cycle_surface(&mut self, forward: bool, cx: &mut Context<Self>) {
        if !self.layout.is_open(Panel::RightPanel) {
            self.toggle(Panel::RightPanel, cx);
        }
        let current = self.surfaces.read(cx).open_surface();
        let surface = if forward {
            ginka_ui::surface::Surface::next(current)
        } else {
            ginka_ui::surface::Surface::previous(current)
        };
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.show(surface, cx));
    }

    fn on_next_surface(&mut self, _: &NextSurface, _: &mut Window, cx: &mut Context<Self>) {
        self.cycle_surface(true, cx);
    }

    fn on_previous_surface(&mut self, _: &PreviousSurface, _: &mut Window, cx: &mut Context<Self>) {
        self.cycle_surface(false, cx);
    }

    fn cycle_terminal_tab(&mut self, previous: bool, cx: &mut Context<Self>) {
        let moved = if previous {
            self.terminals.focus_previous()
        } else {
            self.terminals.focus_next()
        };
        if moved {
            self.terminal_search = None;
            self.persist();
            cx.notify();
        }
    }

    fn on_next_terminal_tab(
        &mut self,
        _: &NextTerminalTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_terminal_tab(false, cx);
    }

    fn on_previous_terminal_tab(
        &mut self,
        _: &PreviousTerminalTab,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_terminal_tab(true, cx);
    }

    /// Whether a recorded destination still exists in the daemon's latest list.
    fn navigation_target_available(
        target: &NavigationTarget,
        projects: &[ProjectRow],
        rows: &[SessionRow],
    ) -> bool {
        match target {
            NavigationTarget::Home(None) => true,
            NavigationTarget::Home(Some(project)) => {
                projects.iter().any(|candidate| &candidate.name == project)
            }
            NavigationTarget::Workspace(workspace) => rows
                .iter()
                .any(|row| &row.workspace == workspace && !row.archived),
        }
    }

    /// Whether the two title-bar history directions can reach a live target.
    fn navigation_capabilities(&self, cx: &App) -> (bool, bool) {
        let rows = self.sidebar.read(cx).rows();
        let available = |target: &NavigationTarget| {
            Self::navigation_target_available(target, &self.projects, rows)
        };
        (
            self.navigation.can_go_back_where(available),
            self.navigation.can_go_forward_where(available),
        )
    }

    /// Move through project/session visits, skipping removed or archived workspaces.
    fn navigate_history(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let projects = self.projects.clone();
        let rows = self.sidebar.read(cx).shared_rows();
        let available =
            |target: &NavigationTarget| Self::navigation_target_available(target, &projects, &rows);
        let target = if backwards {
            self.navigation.back_where(available)
        } else {
            self.navigation.forward_where(available)
        };
        match target {
            Some(NavigationTarget::Home(project)) => self.start_new_chat(project, window, cx),
            Some(NavigationTarget::Workspace(workspace)) => self
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx)),
            None => {}
        }
    }

    fn on_navigate_back(&mut self, _: &NavigateBack, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_history(true, window, cx);
    }

    fn on_navigate_forward(
        &mut self,
        _: &NavigateForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_history(false, window, cx);
    }

    fn on_switch_session(
        &mut self,
        action: &SwitchSession,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select_shortcut(action.0, cx));
    }

    /// Open find-in-page for the persisted conversation on screen.
    fn on_find_transcript(
        &mut self,
        _: &FindTranscript,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .terminal_search
            .as_ref()
            .is_some_and(|search| self.terminals.active_id().as_ref() == Some(&search.terminal))
        {
            self.terminal_search
                .as_ref()
                .expect("the terminal search was just checked")
                .query
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
            return;
        }
        if self.terminal_focus.is_focused(window) && self.terminals.active_id().is_some() {
            self.open_terminal_search(window, cx);
            return;
        }
        if self
            .session
            .as_ref()
            .and_then(|row| row.session.as_ref())
            .is_none()
        {
            return;
        }
        if let Some(search) = self.transcript_search.as_ref() {
            search.query.read(cx).focus_handle(cx).focus(window, cx);
            return;
        }
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("transcript.search.placeholder").to_string())
        });
        cx.subscribe(&query, |this, query, event: &InputEvent, cx| match event {
            InputEvent::Change => this.search_transcript(query.read(cx).value().to_string(), cx),
            InputEvent::PressEnter { shift, .. } => this.step_transcript_search(
                if *shift {
                    ginka_ui::search::Direction::Previous
                } else {
                    ginka_ui::search::Direction::Next
                },
                cx,
            ),
            _ => {}
        })
        .detach();
        query.read(cx).focus_handle(cx).focus(window, cx);
        self.transcript_search = Some(TranscriptSearch {
            query,
            typed: String::new(),
            matches: Vec::new(),
            chosen: None,
            loading: false,
            error: None,
        });
        cx.notify();
    }

    /// Ask the daemon for matches, discarding a reply after the query moved on.
    fn search_transcript(&mut self, query: String, cx: &mut Context<Self>) {
        let Some(search) = self.transcript_search.as_mut() else {
            return;
        };
        search.typed = query.clone();
        search.matches.clear();
        search.chosen = None;
        search.error = None;
        if query.trim().is_empty() {
            search.loading = false;
            cx.notify();
            return;
        }
        let Some((session, workspace)) = self.session.as_ref().and_then(|row| {
            row.session
                .as_ref()
                .map(|session| (session.clone(), row.workspace.clone()))
        }) else {
            return;
        };
        search.loading = true;
        cx.notify();
        let link = self.link.clone();
        let expected_query = query.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.search_sessions(workspace, query).await })
                .await;
            this.update(cx, |this, cx| {
                let still_open =
                    this.session.as_ref().and_then(|row| row.session.as_ref()) == Some(&session);
                let Some(search) = this.transcript_search.as_mut() else {
                    return;
                };
                if !still_open || search.typed != expected_query {
                    return;
                }
                search.loading = false;
                match result {
                    Ok(matches) => {
                        search.matches = ginka_ui::search::matches_for_session(matches, &session);
                        search.chosen = (!search.matches.is_empty()).then_some(0);
                        search.error = None;
                    }
                    Err(error) => search.error = Some(error),
                }
                this.scroll_to_search_hit();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Move to another match and keep the selected block in view.
    fn step_transcript_search(
        &mut self,
        direction: ginka_ui::search::Direction,
        cx: &mut Context<Self>,
    ) {
        let Some(search) = self.transcript_search.as_mut() else {
            return;
        };
        search.chosen = ginka_ui::search::step(search.matches.len(), search.chosen, direction);
        self.scroll_to_search_hit();
        cx.notify();
    }

    /// Scroll the persisted match's folded transcript block into view.
    fn scroll_to_search_hit(&mut self) {
        let Some(seq) = self.transcript_search.as_ref().and_then(|search| {
            search
                .chosen
                .and_then(|index| search.matches.get(index))
                .map(|found| found.seq)
        }) else {
            return;
        };
        if let Some(index) = self.transcript.block_index_for_seq(seq) {
            self.show_transcript_block(index);
        }
    }

    /// Close the palette and hand the keyboard back to what had it.
    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.palette.take().and_then(|palette| palette.returns_to) {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Open the palette, or close it if it is already open.
    fn on_toggle_palette(
        &mut self,
        _: &TogglePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        let returns_to = window.focused(cx);
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("palette.placeholder").to_string())
        });
        let selected_text = TextSelection::selected_text(window, cx);
        query.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&query, |this, query, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let typed = query.read(cx).value().to_string();
                if let Some(palette) = this.palette.as_mut() {
                    palette.typed = typed;
                    // The list moved under the cursor, so the cursor goes back
                    // to the top: Return must never run something the reader
                    // has not looked at.
                    palette.chosen = 0;
                    palette.scroll.scroll_to_item(0);
                }
                cx.notify();
            }
        })
        .detach();
        self.hosts.update(cx, |hosts, cx| hosts.reload(cx));
        self.palette = Some(Palette {
            query,
            typed: String::new(),
            chosen: 0,
            scroll: ScrollHandle::new(),
            selected_text: ginka_ui::transcript::selected_quote(&selected_text).map(str::to_owned),
            returns_to,
        });
        cx.notify();
    }

    /// The entries the palette is offering, in the order it offers them.
    fn palette_entries(&self, cx: &App) -> Vec<ginka_ui::palette::Entry> {
        let Some(palette) = self.palette.as_ref() else {
            return Vec::new();
        };
        let rows = self.sidebar.read(cx).shared_rows();
        let (can_go_back, can_go_forward) = self.navigation_capabilities(cx);
        let mut entries = ginka_ui::palette::entries(
            &self.layout,
            &rows,
            self.session.as_ref().map(|row| row.indexed),
            self.session
                .as_ref()
                .and_then(|row| row.session.as_ref())
                .is_some(),
            can_go_back,
            can_go_forward,
        );
        entries.extend(ginka_ui::palette::row_entries(
            self.sidebar.read(cx).selected_row(),
        ));
        entries.extend(ginka_ui::palette::project_entries(
            self.sidebar.read(cx).selected_project_place(),
        ));
        entries.extend(ginka_ui::palette::quick_command_entries(
            &self.quick_commands,
            self.session.is_some(),
        ));
        entries.extend(ginka_ui::palette::prompt_link_entries(
            !self.composer.read(cx).value().trim().is_empty(),
            self.target_project.is_some(),
        ));
        entries.extend(ginka_ui::palette::host_entries(
            &self.hosts.read(cx).names(),
            self.link.host(),
        ));
        let active = self.terminals.active();
        entries.extend(ginka_ui::palette::terminal_entries(
            ginka_ui::palette::TerminalActions {
                tabs: self.terminals.tabs().len(),
                has_output: active.is_some_and(|tab| !tab.screen.text().is_empty()),
                has_selection: self.quoteable_terminal_selection().is_some(),
                split: self.terminals.split_ids().is_some(),
                browsing_history: active.is_some_and(|tab| tab.screen.display_offset() > 0),
                close_armed: active.is_some_and(|tab| self.terminals.close_confirmation(&tab.id)),
            },
        ));
        entries.extend(ginka_ui::palette::transcript_entries(
            self.session.is_some() && palette.selected_text.is_some(),
        ));
        entries.extend(self.workspace_sessions.iter().map(|session| {
            let title = session.title.as_deref().unwrap_or(&session.id.0);
            ginka_ui::palette::Entry {
                id: format!("conversation:{}", session.id.0),
                label: rust_i18n::t!("palette.conversation.switch", title = title).to_string(),
                hint: Some(session.agent.clone()),
                command: ginka_ui::palette::Command::SwitchConversation(session.id.clone()),
            }
        }));
        if self.session.is_some() {
            entries.push(ginka_ui::popout::entry(self.is_popout()));
        }
        if self.is_popout() {
            entries.retain(|entry| ginka_ui::popout::offers(&entry.command));
        }
        ginka_ui::palette::filter(entries, &palette.typed)
    }

    /// Move the cursor through the palette without leaving the keyboard.
    fn palette_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.palette_entries(cx);
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                self.close_palette(window, cx);
            }
            "down" => {
                palette.chosen = (palette.chosen + 1).min(found.len().saturating_sub(1));
                palette.scroll.scroll_to_item(palette.chosen);
                cx.notify();
            }
            "up" => {
                palette.chosen = palette.chosen.saturating_sub(1);
                palette.scroll.scroll_to_item(palette.chosen);
                cx.notify();
            }
            "enter" => {
                if let Some(entry) = found.get(palette.chosen) {
                    let command = entry.command.clone();
                    let selected_text = self
                        .palette
                        .as_ref()
                        .and_then(|palette| palette.selected_text.clone());
                    self.close_palette(window, cx);
                    self.run_command(command, selected_text.as_deref(), window, cx);
                }
            }
            _ => {}
        }
    }

    /// Do what a palette entry says.
    fn run_command(
        &mut self,
        command: ginka_ui::palette::Command,
        selected_text: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ginka_ui::palette::Command;
        match command {
            Command::TogglePanel(panel) => self.toggle(panel, cx),
            Command::ShowSurface(surface) => self.show_surface(surface, cx),
            Command::RunQuick(command) => self.run_quick(command, window, cx),
            Command::ToggleAppearance => self.toggle_appearance(window, cx),
            Command::ShowSteps(steps) => self.show_steps(steps, cx),
            Command::ConversationAlone => self.toggle_conversation_alone(cx),
            Command::PopOut => self.on_pop_out(&PopOut, window, cx),
            Command::OpenHost(name) => {
                if let Err(error) = crate::hosts::open_window(&name) {
                    self.show_notice(format!("{error:#}"), cx);
                }
            }
            Command::SearchEverywhere => self.on_search_everywhere(&SearchEverywhere, window, cx),
            Command::ResumeFromCli => self.open_resume(window, cx),
            Command::ImportFromCli => self.open_import(window, cx),
            Command::OpenInCli => self.open_in_cli(window, cx),
            Command::CopyCliCommand => self.copy_cli_command(cx),
            Command::CopyConversationLink => self.copy_conversation_link(cx),
            Command::CopyPromptLink(placed) => self.copy_prompt_link(placed, cx),
            Command::NewTerminal => {
                self.bring_terminals_on_screen(cx);
                self.open_terminal(window, cx);
            }
            Command::ToggleTerminalSplit => {
                self.bring_terminals_on_screen(cx);
                self.toggle_terminal_split(window, cx);
            }
            Command::FocusOtherTerminalPane => {
                self.bring_terminals_on_screen(cx);
                self.focus_other_terminal_pane(window, cx);
            }
            Command::FindTerminal => {
                self.bring_terminals_on_screen(cx);
                self.open_terminal_search(window, cx);
            }
            Command::CopyTerminalOutput => self.copy_terminal_output(cx),
            Command::CopyTerminalContext => self.copy_terminal_context(cx),
            Command::QuoteTerminalSelection => self.quote_terminal_selection(window, cx),
            Command::QuoteTranscriptSelection => {
                if let Some(selection) = selected_text {
                    self.quote_in_composer(selection, window, cx);
                }
            }
            Command::NextTerminal => {
                self.bring_terminals_on_screen(cx);
                self.cycle_terminal_tab(false, cx);
                self.terminal_focus.focus(window, cx);
            }
            Command::PreviousTerminal => {
                self.bring_terminals_on_screen(cx);
                self.cycle_terminal_tab(true, cx);
                self.terminal_focus.focus(window, cx);
            }
            Command::TerminalToLive => {
                self.bring_terminals_on_screen(cx);
                self.terminal_to_live(cx);
                self.terminal_focus.focus(window, cx);
            }
            Command::CloseTerminal => {
                self.bring_terminals_on_screen(cx);
                if let Some(terminal) = self.terminals.active_id() {
                    self.request_terminal_close(terminal, cx);
                }
            }
            Command::IndexWorkspace => self.index_workspace(window, cx),
            Command::AttachFiles => self.choose_attachments(window, cx),
            Command::StashPrompt => self.on_stash_prompt(&StashPrompt, window, cx),
            Command::FindTranscript => self.on_find_transcript(&FindTranscript, window, cx),
            Command::TogglePromptOutline => {
                self.prompt_outline_open = !self.prompt_outline_open;
            }
            Command::NextSession => self.on_next_session(&NextSession, window, cx),
            Command::PreviousSession => self.on_previous_session(&PreviousSession, window, cx),
            Command::CloseAllTabs => self.close_all_tabs(window, cx),
            Command::OpenBoard => self.open_board(window, cx),
            Command::Project(action) => self.sidebar.update(cx, |sidebar, cx| {
                sidebar.act_on_selected_project(action, window, cx)
            }),
            Command::Row(action) => self.sidebar.update(cx, |sidebar, cx| {
                sidebar.act_on_selected(action, window, cx)
            }),
            Command::NavigateBack => self.navigate_history(true, window, cx),
            Command::NavigateForward => self.navigate_history(false, window, cx),
            Command::Switch(workspace) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
            }
            Command::SwitchConversation(session) => self.choose_conversation(&session, window, cx),
        }
        cx.notify();
    }

    fn on_toggle_terminal_dock(
        &mut self,
        _: &ToggleTerminalDock,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle(Panel::TerminalDock, cx);
        if self.layout.is_open(Panel::TerminalDock) {
            self.open_first_terminal(window, cx);
        }
    }

    /// A title-bar control that opens or closes a panel.
    ///
    /// The icon reports the state rather than the action -- an open panel shows
    /// the "close" variant -- which is what VS Code does and what makes the
    /// control readable without hovering it.
    fn panel_toggle(
        &self,
        panel: Panel,
        open_icon: IconName,
        closed_icon: IconName,
        cx: &mut Context<Self>,
        // Nothing here borrows `cx`: without `use<>` the built control would,
        // and a header that holds one could not bind the next one.
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        let open = self.layout.is_open(panel);
        let color = if open {
            tokens.colors().text_secondary
        } else {
            tokens.colors().text_muted
        };
        let hover_bg = tokens.colors().bg_raised;

        div()
            .id(SharedString::from(format!("toggle-{}", panel.label())))
            .p_1()
            .rounded(px(tokens.radius.control))
            .hover(move |this| this.bg(hover_bg))
            .child(
                Icon::new(if open { open_icon } else { closed_icon })
                    .size_4()
                    .text_color(color),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(panel, cx)))
    }

    /// Handle presses bubbling from every column, including empty panes.
    /// Modals and popovers are siblings, outside this drag target.
    fn window_body(&self, cx: &mut Context<Self>) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| {
                    this.header_drag.press(event.position);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, _| {
                    if this.header_drag.release(event.position) && event.click_count == 2 {
                        window.titlebar_double_click();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                let held = event.pressed_button == Some(MouseButton::Left) && !cx.has_active_drag();
                if this.header_drag.moved(event.position, held) {
                    window.start_window_move();
                }
            }))
    }

    /// The window's own controls, across the top of the leading column.
    ///
    /// Room for the traffic lights, then the sidebar toggle and the history
    /// arrows. It sits on the sidebar while there is one and moves onto the
    /// centre column when the sidebar is closed, because the lights do not
    /// move with it.
    fn window_controls(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (can_go_back, can_go_forward) = self.navigation_capabilities(cx);

        h_flex()
            .id("window-controls")
            .flex_shrink_0()
            .h(HEADER_HEIGHT)
            .pl(leading_inset(window.is_fullscreen()))
            .pr_2()
            .gap_1()
            .items_center()
            .child(self.panel_toggle(
                Panel::Sidebar,
                IconName::PanelLeftClose,
                IconName::PanelLeftOpen,
                cx,
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .pl_1()
                    .gap_1p5()
                    .items_center()
                    // Dimmer than the word it sits by: it signs the window,
                    // and is not a control.
                    .child(
                        Icon::empty()
                            .path(ginka_ui::assets::icon::GINKA_MARK)
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(Tokens::global(cx).colors().text_secondary),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .font_semibold()
                            .text_color(Tokens::global(cx).colors().text_primary)
                            .truncate()
                            .child("Ginka"),
                    ),
            )
            .child(
                Button::new("navigation-back")
                    .ghost()
                    .compact()
                    .disabled(!can_go_back)
                    .tooltip(rust_i18n::t!("navigation.back").to_string())
                    .child(Icon::new(IconName::ArrowLeft).size_4())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.navigate_history(true, window, cx)),
                    ),
            )
            .child(
                Button::new("navigation-forward")
                    .ghost()
                    .compact()
                    .disabled(!can_go_forward)
                    .tooltip(rust_i18n::t!("navigation.forward").to_string())
                    .child(Icon::new(IconName::ArrowRight).size_4())
                    .on_click(
                        cx.listener(|this, _, window, cx| this.navigate_history(false, window, cx)),
                    ),
            )
    }

    /// The strip across the top of the centre column: what the conversation is,
    /// and the controls for the panels either side of it. `docs/ui.md` §3.1.
    ///
    /// It carries the window controls too when the sidebar is closed, which is
    /// the only arrangement where the centre column is the leading one.
    fn column_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Copied out: the toggles below need `cx` mutably to bind their
        // listeners, and a borrow of the theme held across that is a borrow
        // held across the whole strip.
        let tokens = Tokens::global(cx).clone();
        let secondary = tokens.colors().text_secondary;
        let primary = tokens.colors().text_primary;
        let leading = !self.layout.is_open(Panel::Sidebar);
        let session = self.session.clone();
        // Where this is, then what it is: the project, and the conversation in
        // it. With neither, nothing: an empty window is not an error, and a
        // placeholder title would be the only thing claiming otherwise.
        let project = self.project_label(cx);
        let mark = self
            .project_key()
            .zip(project.as_ref())
            .map(|(name, label)| chrome::project_mark(&name, label, cx));
        let title: Option<SharedString> = match &session {
            Some(session) => Some(session.title.clone()),
            None => project
                .is_some()
                .then(|| rust_i18n::t!("tabs.new").to_string().into()),
        };
        // Only when the centre column is the leading one, which is the one
        // arrangement where the traffic lights sit over it.
        let sidebar_toggle = (leading && !self.is_popout()).then(|| {
            self.panel_toggle(
                Panel::Sidebar,
                IconName::PanelLeftClose,
                IconName::PanelLeftOpen,
                cx,
            )
        });
        let new_chat = div()
            .id("header-new-chat")
            .p_1()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .hover(|this| this.bg(tokens.colors().bg_raised))
            .child(Icon::new(IconName::Plus).size_4().text_color(secondary))
            .on_click(cx.listener(|this, _, window, cx| {
                let project = this.target_project.clone();
                this.start_new_chat(project, window, cx);
            }));
        let dock_toggle = self.panel_toggle(
            Panel::TerminalDock,
            IconName::PanelBottom,
            IconName::PanelBottomOpen,
            cx,
        );
        let right_toggle = self.panel_toggle(
            Panel::RightPanel,
            IconName::PanelRightClose,
            IconName::PanelRightOpen,
            cx,
        );
        // One conversation is named by the breadcrumb; a strip earns its place
        // when there is a second one to switch to.
        let has_tabs = self.tabs.tabs().len() > 1 && !self.is_popout();
        let attempts = self.session.as_ref().map_or(0, |row| {
            ginka_ui::fan_out::siblings(self.sidebar.read(cx).rows(), row).len()
        });
        let compare_chip = (attempts > 0).then(|| {
            Button::new("open-compare")
                .ghost()
                .compact()
                .label(rust_i18n::t!("compare.chip", count = attempts).to_string())
                .on_click(cx.listener(|this, _, _, cx| this.open_compare(cx)))
        });
        let tab_strip = has_tabs.then(|| self.tab_strip(cx));

        h_flex()
            .id("column-header")
            .flex_shrink_0()
            .w_full()
            .h(HEADER_HEIGHT)
            .pr_3()
            .gap_2()
            .items_center()
            .when(leading, |this| {
                this.pl(leading_inset(window.is_fullscreen()))
            })
            .when(!leading, |this| this.pl_4())
            .children(sidebar_toggle)
            .when(has_tabs, |this| {
                this.child(tab_strip.unwrap_or_else(|| div().into_any_element()))
            })
            .when(!has_tabs, |this| {
                this.child(
                    h_flex()
                        .flex_1()
                        .gap_2()
                        .items_center()
                        .overflow_hidden()
                        .text_size(px(13.5))
                        .children(mark)
                        .children(project.map(|project| {
                            div()
                                .flex_shrink_0()
                                .max_w(px(180.))
                                .text_color(secondary)
                                .truncate()
                                .child(project)
                        }))
                        .children(title.map(|title| {
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                .child(div().text_color(tokens.colors().text_muted).child("/"))
                                .child(
                                    div()
                                        .min_w_0()
                                        .font_medium()
                                        .text_color(primary)
                                        .truncate()
                                        .child(title),
                                )
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .children(compare_chip)
                    .children((!self.is_popout()).then_some(new_chat))
                    .children(self.return_button(cx))
                    .child(dock_toggle)
                    .child(right_toggle),
            )
    }

    /// The conversation, folded from the daemon's event stream.
    fn transcript(&self, selected_text: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let scroller = list(
            self.transcript_list.clone(),
            cx.processor(|this, index: usize, _window, cx| this.transcript_item(index, cx)),
        )
        .flex_1()
        .size_full();
        v_flex()
            .id("transcript")
            .relative()
            .flex_1()
            .min_h_0()
            .children(self.transcript_outline(cx))
            .children(self.transcript_search_bar(cx))
            .child(scroller)
            .children(self.transcript_selection_action(selected_text, cx))
            .into_any_element()
    }

    /// One item of the transcript list: a block, or — last — the activity
    /// line. Padded here rather than on the list, so the list's own scroll
    /// area is the whole column.
    fn transcript_item(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let blocks = self.transcript.blocks().len();
        let tokens = Tokens::global(cx).clone();
        if self.transcript.has_earlier() {
            if index == 0 {
                return div()
                    .w_full()
                    .pt_6()
                    .pb_3()
                    .flex()
                    .justify_center()
                    .child(
                        Button::new("transcript-earlier")
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("transcript.earlier").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.show_earlier(None, cx))),
                    )
                    .into_any_element();
            }
            return self.transcript_block_item(index - 1, blocks, &tokens, cx);
        }
        self.transcript_block_item(index, blocks, &tokens, cx)
    }

    /// A block of the transcript, or — past the last — the activity line.
    fn transcript_block_item(
        &mut self,
        index: usize,
        blocks: usize,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let frame = div()
            .w_full()
            .px_4()
            .pt(if index == 0 { px(24.) } else { px(0.) });
        if index >= blocks {
            return frame
                .pb_6()
                .child(
                    div()
                        .w_full()
                        .max_w(px(TRANSCRIPT_MEASURE))
                        .mx_auto()
                        .children(self.activity_line(cx)),
                )
                .into_any_element();
        }
        let place = self.work.get(index).copied().unwrap_or_default();
        let heading = place.heading.map(|heading| self.work_heading(heading, cx));
        if place.role == Role::Folded && heading.is_none() {
            return frame.into_any_element();
        }
        // Steps are lines of one log, so they sit together; everything else
        // is a thing said and has air under it.
        let role = |at: usize| self.work.get(at).map(|place| place.role);
        let in_log = matches!(place.role, Role::Step | Role::Folded)
            && matches!(role(index + 1), Some(Role::Step | Role::Folded));
        let hit = self.transcript_search.as_ref().and_then(|search| {
            search
                .chosen
                .and_then(|chosen| search.matches.get(chosen))
                .and_then(|found| self.transcript.block_index_for_seq(found.seq))
        });
        let block = match &self.transcript.blocks()[index] {
            _ if place.role == Role::Folded => div().into_any_element(),
            // Only the tail is still being written; every block before it is
            // finished text.
            TranscriptBlock::Assistant { text } if index + 1 == blocks => self.block(
                index,
                &TranscriptBlock::Assistant {
                    text: self.reveal.shown(text).to_string(),
                },
                cx,
            ),
            block => self.block(index, block, cx),
        };
        frame
            .child(
                div()
                    .w_full()
                    .max_w(px(TRANSCRIPT_MEASURE))
                    .mx_auto()
                    .mb(if in_log {
                        px(0.)
                    } else if place.role == Role::Step {
                        px(14.)
                    } else {
                        px(20.)
                    })
                    .when(hit == Some(index), |this| {
                        this.rounded(px(tokens.radius.surface))
                            .bg(tokens.colors().row_active())
                    })
                    .children(heading)
                    .child(block),
            )
            .into_any_element()
    }

    /// A selection-scoped quote action that does not move the transcript.
    ///
    /// A mouse press clears the toolkit's window selection before its click is
    /// delivered, so the action retains the render-time text and handles mouse
    /// activation on press. Keyboard and touch activation keep the ordinary
    /// button click path.
    fn transcript_selection_action(
        &self,
        selected_text: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let selected_text = selected_text?;
        let mouse_text = selected_text.clone();
        let click_text = selected_text;
        let label = rust_i18n::t!("transcript.quote_selection").to_string();
        let note_label = rust_i18n::t!("transcript.note_selection").to_string();
        let note_mouse = mouse_text.clone();
        let note_click = click_text.clone();

        Some(
            h_flex()
                .absolute()
                .top_2()
                .right_3()
                .gap_1()
                .child(
                    Button::new("note-transcript-selection")
                        .compact()
                        .tooltip(note_label.clone())
                        .accessibility_label(note_label.clone())
                        .label(note_label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.save_selection_as_note(&note_mouse, cx)
                            }),
                        )
                        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                            if !matches!(event, ClickEvent::Mouse(_)) {
                                this.save_selection_as_note(&note_click, cx);
                            }
                        })),
                )
                .child(
                    Button::new("quote-transcript-selection")
                        .compact()
                        .tooltip(label.clone())
                        .accessibility_label(label.clone())
                        .label(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.quote_in_composer(&mouse_text, window, cx)
                            }),
                        )
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            if !matches!(event, ClickEvent::Mouse(_)) {
                                this.quote_in_composer(&click_text, window, cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    /// A bounded list of the conversation's top-level prompts.
    ///
    /// The folded transcript supplies drawable block indexes, so choosing an
    /// item uses the same scroll path as persisted search without asking the
    /// daemon to rediscover text already on screen.
    fn transcript_outline(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        const LABEL_CHARS: usize = 72;

        // One prompt is the top of the conversation; a list of it is a button
        // that goes where the reader already is.
        let count = self.transcript.prompt_outline().len();
        if count < 2 {
            return None;
        }

        let tokens = Tokens::global(cx).clone();
        let open = self.prompt_outline_open;
        // Labelled only while the list is open: closed, it shows a count, and
        // this is drawn on every frame of an answer.
        let rows = open.then(|| {
            let prompts = self
                .transcript
                .prompt_outline()
                .enumerate()
                .map(|(number, (block, prompt))| {
                    (
                        number + 1,
                        block,
                        ginka_ui::transcript::prompt_outline_label(prompt, LABEL_CHARS),
                    )
                })
                .collect::<Vec<_>>();
            v_flex()
                .w_full()
                .max_h(px(184.))
                .px_3()
                .pb_2()
                .gap_0p5()
                .overflow_y_scrollbar()
                .children(prompts.into_iter().map(|(number, block, label)| {
                    Button::new(SharedString::from(format!("prompt-outline-{block}")))
                        .ghost()
                        .w_full()
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .child(
                                    div()
                                        .w(px(24.))
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(number.to_string()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_sm()
                                        .text_color(tokens.colors().text_secondary)
                                        .child(label),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show_transcript_block(block);
                            cx.notify();
                        }))
                }))
        });

        Some(
            v_flex()
                .w_full()
                // A strip only while it holds the list; closed, it is one quiet
                // button over the conversation.
                .when(open, |this| {
                    this.border_b_1()
                        .border_color(tokens.colors().border_subtle)
                        .bg(tokens.colors().bg_surface)
                })
                .child(
                    h_flex().w_full().h(px(34.)).px_3().justify_end().child(
                        Button::new("toggle-prompt-outline")
                            .ghost()
                            .compact()
                            .tooltip(rust_i18n::t!("transcript.outline.tooltip").to_string())
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        Icon::new(if open {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size_3(),
                                    )
                                    .child(
                                        rust_i18n::t!("transcript.outline.label", count = count)
                                            .to_string(),
                                    ),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.prompt_outline_open = !this.prompt_outline_open;
                                cx.notify();
                            })),
                    ),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// Find-in-page controls above the conversation.
    fn transcript_search_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let search = self.transcript_search.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let count = match (&search.error, search.loading, search.chosen) {
            (Some(_), _, _) => rust_i18n::t!("transcript.search.failed").to_string(),
            (_, true, _) => rust_i18n::t!("transcript.search.searching").to_string(),
            (_, false, Some(chosen)) => format!("{} / {}", chosen + 1, search.matches.len()),
            _ => format!("0 / {}", search.matches.len()),
        };
        let excerpt = search
            .chosen
            .and_then(|chosen| search.matches.get(chosen))
            .map(|found| found.excerpt.clone())
            .or_else(|| search.error.clone());
        Some(
            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(tokens.colors().border_subtle)
                .bg(tokens.colors().bg_surface)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.transcript_search = None;
                        cx.notify();
                    }
                }))
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .items_center()
                        .child(div().flex_1().child(ginka_ui::field::input(&search.query)))
                        .child(
                            div()
                                .min_w(px(58.))
                                .text_xs()
                                .text_color(tokens.colors().text_muted)
                                .child(count),
                        )
                        .child(
                            Button::new("previous-transcript-match")
                                .ghost()
                                .disabled(search.matches.is_empty())
                                .tooltip(rust_i18n::t!("transcript.search.previous").to_string())
                                .child(Icon::new(IconName::ArrowUp).size_3())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_transcript_search(
                                        ginka_ui::search::Direction::Previous,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            Button::new("next-transcript-match")
                                .ghost()
                                .disabled(search.matches.is_empty())
                                .tooltip(rust_i18n::t!("transcript.search.next").to_string())
                                .child(Icon::new(IconName::ArrowDown).size_3())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.step_transcript_search(
                                        ginka_ui::search::Direction::Next,
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            Button::new("close-transcript-search")
                                .ghost()
                                .tooltip(rust_i18n::t!("transcript.search.close").to_string())
                                .child(Icon::new(IconName::Close).size_3())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.transcript_search = None;
                                    cx.notify();
                                })),
                        ),
                )
                .children(excerpt.map(|excerpt| {
                    div()
                        .w_full()
                        .truncate()
                        .text_xs()
                        .text_color(if search.error.is_some() {
                            tokens.colors().status_error
                        } else {
                            tokens.colors().text_secondary
                        })
                        .child(excerpt)
                }))
                .into_any_element(),
        )
    }

    /// The way in that needs nothing else installed: an API key for the agent
    /// Ginka ships with.
    fn setup_key_button(cx: &Context<Self>) -> Button {
        Button::new("setup-api-key")
            .primary()
            .compact()
            .small()
            .label(rust_i18n::t!("home.setup.key").to_string())
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_login_key(ginka_protocol::AccountId("ginka".into()), window, cx)
            }))
    }

    /// What still stands between this machine and a first prompt
    /// (`ginka_ui::home::setup_steps`): an agent that can run, and a project
    /// to run it in. Nothing once both are there.
    fn setup_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let steps = home::setup_steps(&self.agents, self.sidebar.read(cx).project_count());
        if steps.is_empty() {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let rows: Vec<AnyElement> = steps
            .into_iter()
            .enumerate()
            .map(|(number, step)| {
                let (text, action) = match step {
                    home::SetupStep::InstallAgent {
                        agents,
                        commands,
                        built_in,
                    } => {
                        let agents = agents.join(", ");
                        let mut text = if built_in {
                            rust_i18n::t!("home.setup.install", agents = agents)
                        } else {
                            rust_i18n::t!("home.setup.install.only", agents = agents)
                        }
                        .to_string();
                        if let Some((_, command)) = commands.first() {
                            text.push('\n');
                            text.push_str(&rust_i18n::t!(
                                "home.setup.install.with",
                                command = command
                            ));
                        }
                        let copies = commands.into_iter().map(|(agent, command)| {
                            Button::new(SharedString::from(format!("setup-install:{agent}")))
                                .compact()
                                .small()
                                .label(
                                    rust_i18n::t!("home.setup.install.copy", agent = agent)
                                        .to_string(),
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        command.clone(),
                                    ));
                                    this.show_notice(
                                        rust_i18n::t!("home.setup.install.copied").to_string(),
                                        cx,
                                    );
                                }))
                        });
                        (
                            text,
                            Some(
                                v_flex()
                                    .gap_1()
                                    .children(built_in.then(|| Self::setup_key_button(cx)))
                                    .children(copies)
                                    .into_any_element(),
                            ),
                        )
                    }
                    home::SetupStep::SignIn { agents, built_in } => (
                        agents
                            .into_iter()
                            .map(|(id, name)| {
                                rust_i18n::t!("home.setup.sign_in", agent = name, id = id)
                                    .to_string()
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                        built_in.then(|| Self::setup_key_button(cx).into_any_element()),
                    ),
                    home::SetupStep::AddProject => (
                        rust_i18n::t!("home.setup.project").to_string(),
                        Some(
                            Button::new("setup-add-project")
                                .primary()
                                .compact()
                                .label(rust_i18n::t!("home.setup.project.add").to_string())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_project(window, cx)
                                }))
                                .into_any_element(),
                        ),
                    ),
                };
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(
                        div()
                            .w(px(20.))
                            .flex_shrink_0()
                            .text_sm()
                            .text_color(tokens.colors().text_muted)
                            .child(format!("{}.", number + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tokens.colors().text_secondary)
                            .child(text),
                    )
                    .children(action.map(|action| div().flex_shrink_0().child(action)))
                    .into_any_element()
            })
            .collect();
        Some(
            // Inset like the starters under it, so the two line up with the
            // composer rather than sitting a hair wider.
            div()
                .w_full()
                .max_w(px(COLUMN_MEASURE))
                .px_4()
                .child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_2()
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().bg_surface)
                        .border_1()
                        .border_color(tokens.colors().border_subtle)
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(tokens.colors().text_primary)
                                .child(rust_i18n::t!("home.setup.title").to_string()),
                        )
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    /// Whether the centre column is the home screen rather than a
    /// conversation. Once a prompt is away the conversation takes over even
    /// before the first word, because that is where the activity line lives.
    fn shows_home(&self) -> bool {
        // A conversation that is still being read is not an empty one: asking
        // "what shall we build" over it would be a flash of the wrong screen.
        let unread = !self.start_fresh
            && self
                .session
                .as_ref()
                .and_then(|row| row.session.as_ref())
                .is_some_and(|session| self.transcript_of.as_ref() != Some(session));
        self.transcript.is_empty() && !self.is_working() && !unread
    }

    /// The home screen: what the centre column asks before there is a
    /// conversation in it. `docs/ui.md` §3.3.
    ///
    /// One question, naming the project the answer would run in, with the
    /// composer directly under it and the starters under that: the question,
    /// the place to answer it, and ways to begin the answer, in that order.
    /// It scrolls, so a short window can still reach all three.
    fn home(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let project = self.project_label(cx);
        let heading = v_flex()
            .w_full()
            .max_w(px(COLUMN_MEASURE))
            .mx_auto()
            .px_4()
            .pb_2()
            .gap_2()
            .text_center()
            .child(
                div()
                    .text_size(px(30.))
                    .line_height(px(38.))
                    .font_semibold()
                    .text_color(tokens.colors().text_primary)
                    .child(home::greeting(project.as_deref())),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .line_height(px(22.))
                    .text_color(tokens.colors().text_secondary)
                    .child(rust_i18n::t!("home.subtitle").to_string()),
            );
        let setup = self.setup_card(cx);
        let composer = self.composer(cx).into_any_element();
        let question = self.question_form_view(cx);
        // A reader with work under way is offered that work; the starters are
        // for the one who has none yet, or who has just opened a worktree.
        let below = self
            .home_returning(&tokens, cx)
            .unwrap_or_else(|| self.home_starters(&tokens, cx));

        div()
            .id("home")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .min_h(relative(1.))
                    .justify_center()
                    .py_8()
                    .gap_5()
                    .child(heading)
                    .children(setup.map(|card| h_flex().w_full().justify_center().child(card)))
                    .children(question)
                    .child(composer)
                    .child(below),
            )
            .into_any_element()
    }

    /// What is waiting on the reader and where they left off, in two cards
    /// under the composer. `None` with nothing to return to, or with a
    /// conversation already open — this is a way in, not a dashboard.
    fn home_returning(&self, tokens: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.session.is_some() {
            return None;
        }
        let rows = self.sidebar.read(cx).shared_rows();
        let returning = home::returning(&rows);
        if returning.is_empty() {
            return None;
        }
        let cards = [
            (
                "needs-you",
                rust_i18n::t!("board.needs_you").to_string(),
                rust_i18n::t!("home.needs_you.subtitle").to_string(),
                returning.needs_you,
            ),
            (
                "pick-up",
                rust_i18n::t!("home.pick_up").to_string(),
                rust_i18n::t!("home.pick_up.subtitle").to_string(),
                returning.pick_up,
            ),
        ]
        .into_iter()
        .filter(|(_, _, _, (listed, _))| !listed.is_empty())
        .map(|(id, title, subtitle, (listed, total))| {
            let rows: Vec<AnyElement> = listed
                .into_iter()
                .enumerate()
                .map(|(at, (row, reason))| self.home_row(id, at == 0, row, reason, tokens, cx))
                .collect();
            let waiting = id == "needs-you";
            chrome::tray(cx)
                .flex_1()
                .flex_basis(px(300.))
                .min_w_0()
                .child(
                    h_flex()
                        .w_full()
                        .min_h(px(34.))
                        .pl(px(10.))
                        .pr(px(6.))
                        .gap_2()
                        .items_center()
                        .text_size(px(12.5))
                        .line_height(px(18.))
                        .child(
                            Icon::new(if waiting {
                                IconName::Bell
                            } else {
                                IconName::Undo2
                            })
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(if waiting {
                                tokens.colors().status_attention
                            } else {
                                tokens.colors().text_muted
                            }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_medium()
                                .text_color(if waiting {
                                    tokens.colors().status_attention
                                } else {
                                    tokens.colors().text_secondary
                                })
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(tokens.colors().text_muted)
                                .child(subtitle),
                        )
                        .child(chrome::count(total, cx)),
                )
                .child(chrome::card(cx).px_3().children(rows))
        })
        .collect::<Vec<_>>();
        Some(
            h_flex()
                .w_full()
                .max_w(px(COLUMN_MEASURE))
                .mx_auto()
                .px_4()
                .gap_3()
                .items_start()
                .flex_wrap()
                .children(cards)
                .into_any_element(),
        )
    }

    /// One conversation on a home card: whose it is, why it is here, and the
    /// verb for what to do about it. The whole row opens it; the button says
    /// what opening it is for.
    fn home_row(
        &self,
        card: &'static str,
        first: bool,
        row: &SessionRow,
        reason: home::Reason,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = row.workspace.clone();
        let project = self.sidebar.read(cx).project_title(&row.origin);
        let age = row.age.clone();
        let waiting = card == "needs-you";
        let open = cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
            cx.notify();
        });
        h_flex()
            .id(SharedString::from(format!(
                "home-{card}:{}",
                row.workspace.0
            )))
            .w_full()
            .py_2p5()
            .gap_3()
            .items_center()
            .when(!first, |this| {
                this.border_t_1()
                    .border_color(tokens.colors().border_subtle)
            })
            .cursor_pointer()
            .child(chrome::project_mark(&row.origin, &project, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(row.title.clone()),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            // Only what waits is said in colour: finished work is not
                            // a list of green badges.
                            .children(
                                waiting
                                    .then(|| chrome::pill(reason.label(), reason_tone(reason), cx)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(tokens.colors().text_muted)
                                    .child(if waiting || reason == home::Reason::Done {
                                        format!("{project} · {age}")
                                    } else {
                                        format!("{} · {project} · {age}", reason.label())
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .text_xs()
                    .font_medium()
                    .text_color(if waiting {
                        tokens.colors().text_primary
                    } else {
                        tokens.colors().text_secondary
                    })
                    .child(reason.action()),
            )
            .hover(|this| this.opacity(0.85))
            .on_click(open)
            .into_any_element()
    }

    /// The ways to begin an answer, under the composer: quiet rows, two
    /// across, so the card above them stays the only object on the screen.
    /// Choosing one fills the composer rather than sending it — a starter is
    /// the first half of a sentence the reader finishes.
    fn home_starters(&self, tokens: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let starters = home::starters();
        let rows = starters.chunks(2).map(|pair| {
            h_flex()
                .w_full()
                .gap_1()
                .children(pair.iter().map(|starter| {
                    let prompt = starter.prompt.clone();
                    h_flex()
                        .id(SharedString::from(format!("starter:{}", starter.id)))
                        .flex_1()
                        .min_w_0()
                        .min_h(px(36.))
                        .px(px(DRAFT_INSET))
                        .gap(px(10.))
                        .items_center()
                        .rounded(px(tokens.radius.control))
                        .cursor_pointer()
                        .text_color(tokens.colors().text_secondary)
                        .hover(|this| {
                            this.bg(tokens.colors().row_hover())
                                .text_color(tokens.colors().text_primary)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.use_starter(prompt.clone(), window, cx)
                        }))
                        .child(
                            Icon::empty()
                                .path(starter.icon)
                                .size_4()
                                .flex_shrink_0()
                                .text_color(tokens.colors().text_muted),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .child(starter.label.clone()),
                        )
                        .into_any_element()
                }))
                .into_any_element()
        });
        let rows: Vec<AnyElement> = rows.collect();
        v_flex()
            .w_full()
            .max_w(px(COLUMN_MEASURE))
            .mx_auto()
            .px_4()
            .gap_1()
            .children(rows)
            // A conversation begun in a terminal is carried on here rather
            // than started again: offered wherever there is a folder to look in.
            .when(self.session.is_some(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        // Less the button's own padding, so its icon falls in
                        // the starters' column of icons.
                        .pl(px(DRAFT_INSET - 7.))
                        .pt_2()
                        .child(
                            Button::new("home-resume-cli")
                                .ghost()
                                .small()
                                .icon(IconName::SquareTerminal)
                                .label(rust_i18n::t!("resume.home").to_string())
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.open_resume(window, cx)),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    /// Put a starter in the composer, and leave the cursor in it.
    fn use_starter(&mut self, prompt: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |state, cx| state.set_value(prompt, window, cx));
        self.composer.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// A question the agent is waiting on, with its answers as buttons.
    ///
    /// The options are the agent's own words, so they are sent back verbatim:
    /// a card that paraphrased what the reader chose would be answering a
    /// different question. Once answered it is history, and history is read
    /// rather than clicked.
    fn asked(&self, index: usize, card: &TranscriptBlock, cx: &mut Context<Self>) -> AnyElement {
        let TranscriptBlock::Question {
            id,
            question,
            options,
            answered,
            chosen,
            ..
        } = card
        else {
            return div().into_any_element();
        };
        let (answered, chosen) = (*answered, chosen.as_deref());
        let tokens = Tokens::global(cx).clone();
        // What is asked, then what it is asked about: the command or files,
        // named as the reader knows them rather than from the disk's root.
        let (asks, about) = question.split_once('\n').unwrap_or((question.as_str(), ""));
        let worktree = self.session.as_ref().map(|row| row.path.clone());
        let about = about
            .lines()
            .map(|line| match &worktree {
                Some(worktree) => ginka_ui::work::relative(line, worktree),
                None => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let body = chrome::card(cx)
            .px_4()
            .py_3()
            .gap_2()
            .text_size(px(STEP_SIZE))
            .line_height(px(ASK_LINE))
            .child(
                div()
                    .text_color(if answered {
                        tokens.colors().text_secondary
                    } else {
                        tokens.colors().text_primary
                    })
                    .child(asks.to_string()),
            )
            .children((!about.trim().is_empty()).then(|| {
                div()
                    .text_color(tokens.colors().text_secondary)
                    .child(about)
            }))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(options.iter().enumerate().map(|(at, option)| {
                        let answer = option.clone();
                        let asked = id.to_string();
                        let picked = chosen == Some(option.as_str());
                        div()
                            .id(SharedString::from(format!("ask-{index}-{at}")))
                            .px(px(10.))
                            .py_1()
                            .rounded(px(tokens.radius.control))
                            .bg(match (answered, picked) {
                                (false, _) => tokens.colors().lit(),
                                // What was chosen stays marked in the record.
                                (true, true) => tokens.colors().row_active(),
                                (true, false) => gpui::transparent_black(),
                            })
                            .when(answered, |this| {
                                this.border_1().border_color(tokens.colors().border_subtle)
                            })
                            .text_color(if answered {
                                tokens.colors().text_muted
                            } else {
                                tokens.colors().text_primary
                            })
                            .when(!answered, |this| {
                                this.font_medium()
                                    .shadow(tokens.colors().lift_shadow())
                                    .cursor_pointer()
                                    .hover(|this| this.bg(tokens.colors().surface_hover()))
                            })
                            .when(!answered, |this| {
                                this.on_click(cx.listener(move |this, _, _, cx| {
                                    this.respond(asked.clone(), answer.clone(), cx)
                                }))
                            })
                            .child(option.clone())
                    })),
            );
        asking(answered, cx).child(body).into_any_element()
    }

    /// A plan the agent wants approved, with the two answers it can take.
    fn proposed(
        &self,
        index: usize,
        id: &str,
        plan: &str,
        answered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let approve = id.to_string();
        let reject = id.to_string();
        asking(answered, cx)
            .child(
                chrome::card(cx)
                    .p_4()
                    .text_size(px(PROSE_SIZE))
                    .line_height(px(PROSE_LINE))
                    .text_color(tokens.colors().text_primary)
                    .child(
                        ginka_ui::math::view(("plan", index), plan)
                            .style(chrome::answer_style(cx))
                            .selectable(true),
                    ),
            )
            .children((!answered).then(|| {
                h_flex()
                    .px(px(6.))
                    .pt(px(8.))
                    .pb(px(4.))
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("plan-yes-{index}")))
                            .primary()
                            .h(px(28.))
                            .px_3()
                            .label(rust_i18n::t!("transcript.plan.approve").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // English, because this one is read by the
                                // agent rather than by the user: the label
                                // beside it is what the user reads.
                                this.respond(
                                    approve.clone(),
                                    "Approved. Go ahead with this plan.".into(),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("plan-no-{index}")))
                            .ghost()
                            .h(px(28.))
                            .px_3()
                            .label(rust_i18n::t!("transcript.plan.reject").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.respond(
                                    reject.clone(),
                                    "Not approved. Stop and wait for further instructions.".into(),
                                    cx,
                                )
                            })),
                    )
            }))
            .into_any_element()
    }

    /// Answer whatever the agent is waiting on.
    fn respond(&mut self, request_id: String, response: String, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        let answered_request = request_id.clone();
        let said = response.clone();
        cx.spawn(async move |this, cx| {
            let answered = cx
                .background_spawn(
                    async move { link.respond(&session, &request_id, &response).await },
                )
                .await;
            if answered.is_ok() {
                this.update(cx, |this, cx| {
                    this.transcript.answer(&answered_request, &said);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Keep the pinned form in step with the transcript: a new open card gets
    /// a fresh form, an answered one loses it. Keyboard focus moves to a new
    /// form only while the composer is empty, so a sentence being typed is
    /// never interrupted.
    fn sync_question_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .transcript
            .open_questions()
            .map(|(card, questions)| (card.to_string(), questions.to_vec()));
        let Some((card, questions)) = open else {
            self.question_form = None;
            return;
        };
        if self
            .question_form
            .as_ref()
            .is_some_and(|form| form.card == card)
        {
            return;
        }
        let others: Vec<Entity<InputState>> = questions
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(rust_i18n::t!("question.other.placeholder").to_string())
                });
                cx.subscribe(
                    &field,
                    move |this, field, event: &InputEvent, cx| match event {
                        InputEvent::Change => {
                            let text = field.read(cx).value().to_string();
                            if let Some(open) = this.question_form.as_mut() {
                                open.form.set_other(index, &text);
                                cx.notify();
                            }
                        }
                        InputEvent::Focus => {
                            if let Some(open) = this.question_form.as_mut() {
                                open.form.focus(index);
                                cx.notify();
                            }
                        }
                        InputEvent::PressEnter { .. } => this.send_question_form(cx),
                        _ => {}
                    },
                )
                .detach();
                field
            })
            .collect();
        let focus = cx.focus_handle();
        if self.composer.read(cx).value().trim().is_empty() {
            focus.focus(window, cx);
        }
        self.question_form = Some(OpenQuestionForm {
            card,
            form: ginka_ui::question_form::QuestionForm::new(questions),
            others,
            focus,
        });
    }

    /// Send the pinned form's answers, if every question has one.
    fn send_question_form(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.question_form.as_ref() else {
            return;
        };
        if !open.form.is_complete() {
            return;
        }
        let (card, response) = (open.card.clone(), open.form.answers().encode());
        self.respond(card, response, cx);
    }

    /// Skip the pinned form: every question answered with nothing.
    fn skip_question_form(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.question_form.as_ref() else {
            return;
        };
        let (card, response) = (open.card.clone(), open.form.skip().encode());
        self.respond(card, response, cx);
    }

    /// The agent's open questions, one at a time above the composer, retaining
    /// every answer while Back and Next revisit questions. Numbered choices
    /// have descriptions and an *Other* field. A number picks in the current
    /// question, the number after the last choice moves to *Other*, ↑/↓ change
    /// question and ⌘↩ sends.
    fn question_form_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.question_form.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let form = &open.form;
        let complete = form.is_complete();
        let questions = form.questions().get(form.current()).map(|question| {
            let q = form.current();
            let choices = question.options.iter().enumerate().map(|(c, choice)| {
                let picked = form.is_picked(q, c);
                h_flex()
                    .id(SharedString::from(format!("question-{q}-{c}")))
                    .w_full()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_start()
                    .rounded(px(tokens.radius.control))
                    .when(picked, |this| this.bg(tokens.colors().row_active()))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(open) = this.question_form.as_mut() {
                            open.form.pick(q, c);
                            if !open.form.questions()[q].multi_select {
                                open.others[q]
                                    .update(cx, |field, cx| field.set_value("", window, cx));
                            }
                            open.focus.focus(window, cx);
                            cx.notify();
                        }
                    }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .text_sm()
                                    .text_color(tokens.colors().text_primary)
                                    .child(choice.label.clone()),
                            )
                            .children(choice.description.clone().map(|description| {
                                div()
                                    .text_xs()
                                    .text_color(tokens.colors().text_muted)
                                    .child(description)
                            })),
                    )
                    // A mark as well as the tint: picked is not said by
                    // colour alone (§6.4).
                    .child(if picked {
                        Icon::new(IconName::Check)
                            .size(px(14.))
                            .mt(px(2.))
                            .text_color(tokens.colors().text_primary)
                            .into_any_element()
                    } else {
                        chrome::key_cap((c + 1).to_string(), cx).into_any_element()
                    })
                    .into_any_element()
            });
            let other_number = question.options.len() + 1;
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .px_3()
                        .pb_1()
                        .gap_2()
                        .items_center()
                        .children(question.header.clone().map(|header| {
                            div()
                                .px_1p5()
                                .rounded(px(tokens.radius.mark))
                                .bg(tokens.colors().row_active())
                                .text_xs()
                                .text_color(tokens.colors().text_secondary)
                                .child(header)
                        }))
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .text_color(tokens.colors().text_primary)
                                .child(question.question.clone()),
                        )
                        .when(question.multi_select, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(tokens.colors().text_muted)
                                    .child(rust_i18n::t!("question.several").to_string()),
                            )
                        }),
                )
                .children(choices)
                .child(
                    h_flex()
                        .w_full()
                        .px_3()
                        .pt_1()
                        .gap_3()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(tokens.colors().text_muted)
                                .child(rust_i18n::t!("question.other").to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .child(ginka_ui::field::input(&open.others[q])),
                        )
                        .child(chrome::key_cap(other_number.to_string(), cx)),
                )
                .into_any_element()
        });
        Some(
            v_flex()
                .w_full()
                .max_w(px(COLUMN_MEASURE))
                .mx_auto()
                .px_4()
                .pb_2()
                .child(
                    asking(false, cx)
                        .id("question-form")
                        .track_focus(&open.focus)
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            this.question_form_key(event, window, cx)
                        }))
                        .when(form.questions().len() > 1, |this| {
                            this.child(
                                h_flex()
                                    .w_full()
                                    .pl(px(10.))
                                    .pr(px(4.))
                                    .pb(px(4.))
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .text_color(tokens.colors().text_muted)
                                            .child(
                                                rust_i18n::t!(
                                                    "question.progress",
                                                    current = form.current() + 1,
                                                    total = form.questions().len()
                                                )
                                                .to_string(),
                                            ),
                                    )
                                    .child(
                                        Button::new("question-back")
                                            .ghost()
                                            .small()
                                            .disabled(!form.can_go_back())
                                            .label(rust_i18n::t!("question.back").to_string())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                if let Some(open) = this.question_form.as_mut() {
                                                    open.form.go_back();
                                                    open.focus.focus(window, cx);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        Button::new("question-next")
                                            .ghost()
                                            .small()
                                            .disabled(!form.can_go_next())
                                            .label(rust_i18n::t!("question.next").to_string())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                if let Some(open) = this.question_form.as_mut() {
                                                    open.form.go_next();
                                                    open.focus.focus(window, cx);
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            )
                        })
                        .child(chrome::card(cx).px_1().py_3().children(questions))
                        .child(
                            h_flex()
                                .w_full()
                                .pl(px(10.))
                                .pr(px(4.))
                                .pt(px(6.))
                                .pb(px(2.))
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(rust_i18n::t!("question.keys").to_string()),
                                )
                                .child(
                                    Button::new("question-skip")
                                        .ghost()
                                        .small()
                                        .label(rust_i18n::t!("question.skip").to_string())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.skip_question_form(cx)
                                        })),
                                )
                                .child(
                                    Button::new("question-send")
                                        .primary()
                                        .small()
                                        .disabled(!complete)
                                        .label(rust_i18n::t!("question.send").to_string())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send_question_form(cx)
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A key on the pinned form: numbers pick, ↑/↓ change question, ⌘↩ sends.
    fn question_form_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        if keystroke.key == "enter" && keystroke.modifiers.platform {
            self.send_question_form(cx);
            return;
        }
        let Some(open) = self.question_form.as_mut() else {
            return;
        };
        // Editing words must keep text navigation and number keys in the input.
        if open
            .others
            .iter()
            .any(|field| field.read(cx).focus_handle(cx).is_focused(window))
        {
            return;
        }
        match keystroke.key.as_str() {
            "up" => {
                open.form.go_back();
            }
            "down" => {
                open.form.go_next();
            }
            digit => {
                let Some(number) = digit
                    .parse::<usize>()
                    .ok()
                    .filter(|_| !keystroke.modifiers.modified())
                else {
                    return;
                };
                match open.form.press_number(number) {
                    ginka_ui::question_form::KeyOutcome::Other => {
                        let field = open.others[open.form.current()].clone();
                        field.read(cx).focus_handle(cx).focus(window, cx);
                    }
                    ginka_ui::question_form::KeyOutcome::Picked => {
                        let q = open.form.current();
                        if !open.form.questions()[q].multi_select {
                            open.others[q].update(cx, |field, cx| field.set_value("", window, cx));
                        }
                    }
                    ginka_ui::question_form::KeyOutcome::Ignored => return,
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Deliver a free-text interaction answer from the composer.
    ///
    /// The text and its draft stay put if the daemon rejects a stale card or
    /// the transport disappears. Only an acknowledged delivery clears them.
    fn respond_from_composer(
        &mut self,
        session: SessionId,
        request_id: String,
        response: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        self.submitted = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let answered = cx
                .background_spawn(
                    async move { link.respond(&session, &request_id, &response).await },
                )
                .await;
            let clear_draft = answered.is_ok();
            this.update_in(cx, |this, window, cx| {
                this.submitted = false;
                if clear_draft {
                    this.composer
                        .update(cx, |state, cx| state.set_value("", window, cx));
                }
                cx.notify();
            })
            .ok();
            if clear_draft && let Some(workspace) = workspace {
                let link = this.update(cx, |this, _| this.link.clone()).ok();
                if let Some(link) = link {
                    cx.background_spawn(
                        async move { link.save_draft(&workspace, String::new()).await },
                    )
                    .await;
                }
            }
        })
        .detach();
    }

    /// The line that says the agent is still there.
    ///
    /// An agent between tokens looks exactly like one that has died, and the
    /// first token can take a few seconds. Saying which is which is the
    /// difference between waiting and wondering. It is not shown while text is
    /// arriving: the words are the indicator then.
    fn activity_line(&self, cx: &App) -> Option<AnyElement> {
        if !self.is_working() {
            return None;
        }
        let tokens = Tokens::global(cx);
        let label = match self.transcript.activity() {
            Activity::Writing => return None,
            Activity::Thinking => rust_i18n::t!("transcript.thinking").to_string(),
            // The step's own line, just above, names it.
            Activity::Running { .. } => rust_i18n::t!("transcript.working").to_string(),
        };
        // How long it has been at it: the difference between an agent that is
        // busy and one that is stuck is mostly this number.
        let label = match self.transcript.working_for(chrono::Utc::now().timestamp()) {
            Some(seconds) => format!("{label} {}", ginka_ui::transcript::duration_label(seconds)),
            None => label,
        };

        // A capsule of its own, so the one thing that moves is not taken for
        // another line of the log above it.
        Some(
            h_flex()
                .w_full()
                .child(
                    h_flex()
                        .h(px(28.))
                        .pl(px(9.))
                        .pr(px(12.))
                        .gap_2()
                        .items_center()
                        .rounded(px(tokens.radius.control))
                        .bg(tokens.colors().lifted())
                        .shadow(tokens.colors().lift_shadow())
                        .child(
                            Spinner::new()
                                .xsmall()
                                .color(tokens.colors().status_working),
                        )
                        .child(
                            div()
                                .text_size(px(STEP_SIZE))
                                .line_height(px(STEP_LINE))
                                .text_color(tokens.colors().text_secondary)
                                .child(label),
                        ),
                )
                .into_any_element(),
        )
    }

    /// One folded block of the transcript.
    ///
    /// Each kind is drawn differently on purpose: the reader has to be able to
    /// tell what the agent said from what it was thinking, and both from what
    /// it did.
    fn block(&self, index: usize, block: &TranscriptBlock, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        match block {
            TranscriptBlock::User { text } => {
                v_flex()
                    .w_full()
                    .items_end()
                    .gap_1()
                    .group(message_group(index))
                    .child(
                        div()
                            // Never the full measure: a message that fills the
                            // column is indistinguishable from the agent's reply.
                            .max_w(px(TRANSCRIPT_MEASURE * 0.8))
                            .px(px(13.))
                            .py(px(9.))
                            .rounded(px(tokens.radius.surface))
                            // A quiet lift of the surface: its place on the
                            // right already says whose words these are.
                            .bg(tokens.colors().row_active())
                            .text_size(px(PROSE_SIZE))
                            .line_height(px(PROSE_LINE))
                            .text_color(tokens.colors().text_primary)
                            .child(text.clone()),
                    )
                    .child(
                        self.message_actions(index, "user", text, cx)
                            .children(self.edit_prompt_button(index, text, cx)),
                    )
                    .into_any_element()
            }
            TranscriptBlock::Assistant { text } => {
                // Agents answer in markdown — headings, lists, fenced code —
                // and reading it raw is reading the punctuation instead of the
                // answer. Only the finished blocks are formatted: markdown of
                // half a document re-flows the text under the reader on every
                // frame, so the line still being written is drawn as the plain
                // text it is until its block is done — which a message with
                // something after it, or nobody writing it, already is.
                let role = self.work.get(index).map_or(Role::Shown, |place| place.role);
                let being_written =
                    index + 1 == self.transcript.blocks().len() && self.is_working();
                let (formatted, writing) = if being_written {
                    ginka_ui::transcript::settled(text)
                } else {
                    (text.as_str(), "")
                };
                let linked = match self.session.as_ref() {
                    Some(row) => self.linked_answers.borrow_mut().linked(
                        index,
                        formatted,
                        &row.path,
                        &other_roots(row),
                        ginka_ui::math::writer(),
                    ),
                    None => Arc::new(ginka_ui::transcript::LinkedMarkdown {
                        markdown: ginka_ui::math::shown(formatted).into_owned().into(),
                        targets: Vec::new(),
                    }),
                };
                let linked_click = linked.clone();
                let shell = cx.entity().downgrade();
                v_flex()
                    .w_full()
                    .gap_1()
                    .group(message_group(index))
                    .text_size(px(PROSE_SIZE))
                    .line_height(px(PROSE_LINE))
                    .text_color(tokens.colors().text_primary)
                    // The markdown view sets its own colours, so an aside is
                    // quietened as a whole.
                    .when(role == Role::Aside, |this| this.opacity(0.72))
                    .children((!formatted.is_empty()).then(|| {
                        TextView::markdown(("assistant", index), linked.markdown.clone())
                            .markdown_extensions(ginka_ui::math::extensions())
                            .style(chrome::answer_style(cx))
                            .selectable(true)
                            .on_link_click(move |href, event, window, cx| {
                                if event.is_right_click() {
                                    return;
                                }
                                let Some(target) = linked_click.target(href).cloned() else {
                                    if href.starts_with(ginka_core::links::SCHEME) {
                                        let link = href.to_string();
                                        shell
                                            .update(cx, |this, cx| this.open_link(link, window, cx))
                                            .ok();
                                        return;
                                    }
                                    cx.open_url(href);
                                    return;
                                };
                                let path = target.path.clone();
                                let _ = shell.update(cx, |this, cx| {
                                    if let Some(range) = target.selection_range() {
                                        this.open_file_at(path.clone(), range, window, cx);
                                    } else {
                                        this.open_file(path.clone(), window, cx);
                                    }
                                });
                            })
                    }))
                    .children((!writing.is_empty()).then(|| div().child(writing.to_string())))
                    // An aside is not something to take away, and an
                    // answer's actions are on its turn's own line.
                    .children(
                        (role == Role::Shown && !being_written)
                            .then(|| self.message_actions(index, "assistant", text, cx)),
                    )
                    .into_any_element()
            }
            TranscriptBlock::Reasoning { text } => {
                let line = text.trim().lines().next().unwrap_or_default().to_string();
                self.step(
                    index,
                    Step {
                        kind: "thinking",
                        title: line,
                        output: Some(text),
                        running: false,
                        failed: false,
                    },
                    cx,
                )
            }
            TranscriptBlock::Tool {
                name,
                input,
                output,
                is_error,
                ..
            } => self.step(
                index,
                Step {
                    kind: name,
                    title: self
                        .session
                        .as_ref()
                        .map_or(input.as_str(), |row| {
                            ginka_ui::work::relative(input, &row.path)
                        })
                        .to_string(),
                    running: output.is_none() && self.is_working(),
                    output: output.as_deref(),
                    failed: *is_error,
                },
                cx,
            ),
            TranscriptBlock::Tasks { items } => self.task_card(items, cx),
            TranscriptBlock::Subagent {
                title,
                steps,
                summary,
                is_error,
                ..
            } => self.subagent_card(title, steps, summary.as_deref(), *is_error, cx),
            // Structured questions are answered in the form pinned above the
            // composer; here they leave what was asked, and where to answer.
            TranscriptBlock::Question {
                question,
                questions,
                answered,
                ..
            } if !questions.is_empty() => chrome::tray(cx)
                // Quiet, because the form below is what asks; two cards that
                // both call for the reader are one too many.
                .child(chrome::tray_head(
                    if *answered {
                        rust_i18n::t!("question.answered").to_string()
                    } else {
                        rust_i18n::t!("question.answer_below").to_string()
                    },
                    cx,
                ))
                .child(
                    chrome::card(cx)
                        .px_4()
                        .py_3()
                        .text_size(px(PROSE_SIZE))
                        .line_height(px(PROSE_LINE))
                        .text_color(tokens.colors().text_primary)
                        .child(question.clone()),
                )
                .into_any_element(),
            card @ TranscriptBlock::Question { .. } => self.asked(index, card, cx),
            TranscriptBlock::Plan { id, plan, answered } => {
                self.proposed(index, id, plan, *answered, cx)
            }
            // A turn boundary is where a checkpoint was taken, which is what
            // makes it worth drawing — and what makes it the way back.
            TranscriptBlock::TurnEnd {
                turn,
                seq,
                provider,
                model,
                reasoning_effort,
                service_tier,
            } => {
                let provenance = ginka_ui::transcript::turn_provenance(
                    provider.as_deref().map(ginka_ui::workspace::Agent::name_of),
                    model.as_deref(),
                    reasoning_effort.as_deref(),
                    service_tier.as_deref(),
                );
                // Who answered, how long they worked, and when it ended:
                // MonoCode's "worked for 3s" beside the turn's own provenance.
                // The line over the work already says how long it took.
                let said = self.work.iter().any(|place| {
                    matches!(place.heading, Some(Heading::Work { end, .. }) if end == index)
                });
                let timing = self.transcript.turn_timing(index).map(|timing| {
                    let when = chrono::DateTime::from_timestamp(timing.ended_at, 0)
                        .map(|time| {
                            time.with_timezone(&chrono::Local)
                                .format("%H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                    match timing.seconds.filter(|_| !said) {
                        Some(seconds) => rust_i18n::t!(
                            "transcript.worked",
                            time = ginka_ui::transcript::duration_label(seconds),
                            at = when
                        )
                        .to_string(),
                        None => when,
                    }
                });
                let provenance = match (provenance, timing) {
                    (Some(provenance), Some(timing)) => Some(format!("{provenance} · {timing}")),
                    (provenance, timing) => provenance.or(timing),
                };
                let answer = ginka_ui::work::answer_before(self.transcript.blocks(), index);
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(self.changed_files_card(index, cx))
                    .child(self.turn_line(*turn, *seq, answer, provenance, cx))
                    .into_any_element()
            }
            // A turn that worked says so by being answered. Only an outcome
            // the user has to do something about is worth a line of its own.
            TranscriptBlock::Outcome { state, summary } => match state {
                SessionState::Failed | SessionState::Cancelled => {
                    let colour = match state {
                        SessionState::Failed => tokens.colors().status_error,
                        _ => tokens.colors().text_muted,
                    };
                    h_flex()
                        .w_full()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .rounded(px(tokens.radius.control))
                        .bg(tokens.colors().bg_surface)
                        .border_1()
                        .border_color(colour.opacity(0.4))
                        .text_sm()
                        .text_color(colour)
                        .child(match summary {
                            Some(summary) => summary.clone(),
                            None => state.as_str().to_string(),
                        })
                        .into_any_element()
                }
                _ => div().into_any_element(),
            },
        }
    }

    /// Copy the conversation through `after` onto another agent and show it.
    fn fork_from(
        &mut self,
        after: u64,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.fork_from_as(
            after,
            agent,
            model,
            ginka_ui::handoff::ForkAction::Continue,
            cx,
        );
    }

    /// Whether a fan-out can start from here: a project to cut worktrees in,
    /// and no conversation already under way in this tab.
    fn can_fan_out(&self) -> bool {
        self.target_project.is_some()
            && self
                .session
                .as_ref()
                .is_none_or(|row| row.session.is_none())
    }

    fn toggle_fan_out(&mut self, cx: &mut Context<Self>) {
        self.toggle_picker(Picker::FanOut, cx);
        if self.picker == Some(Picker::FanOut) && self.fan_out.is_none() {
            self.fan_out = Some(FanOutPanel {
                // Every agent that can run, once each, is the ordinary race.
                counts: self
                    .agents
                    .iter()
                    .filter(|agent| agent.is_ready())
                    .map(|agent| (agent.id.clone(), agent.display_name.clone(), 1))
                    .collect(),
                busy: false,
                error: None,
            });
        } else if self.picker.is_none() && self.fan_out.as_ref().is_some_and(|p| !p.busy) {
            self.fan_out = None;
        }
    }

    /// The fan-out panel: an agent a row, how many attempts each, and the way
    /// to start them with what is in the composer.
    fn fan_out_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.fan_out.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let total: usize = panel
            .counts
            .iter()
            .map(|(_, _, count)| count)
            .sum::<usize>()
            .min(ginka_ui::fan_out::MAX_ATTEMPTS);
        let busy = panel.busy;
        let rows: Vec<AnyElement> = panel
            .counts
            .iter()
            .enumerate()
            .map(|(index, (id, name, count))| {
                let count = *count;
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        ginka_ui::workspace::Agent::from_id(id)
                            .glyph()
                            .size_3p5()
                            .text_color(tokens.colors().accent),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .child(name.clone()),
                    )
                    .child(
                        Button::new(("fan-less", index))
                            .ghost()
                            .compact()
                            .disabled(count == 0)
                            .child(Icon::new(IconName::Minus).size_3())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(panel) = this.fan_out.as_mut() {
                                    panel.counts[index].2 = panel.counts[index].2.saturating_sub(1);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .w(px(18.))
                            .text_sm()
                            .text_color(tokens.colors().text_secondary)
                            .child(count.to_string()),
                    )
                    .child(
                        Button::new(("fan-more", index))
                            .ghost()
                            .compact()
                            .disabled(total >= ginka_ui::fan_out::MAX_ATTEMPTS)
                            .child(Icon::new(IconName::Plus).size_3())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(panel) = this.fan_out.as_mut() {
                                    panel.counts[index].2 += 1;
                                }
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id("fan-out-panel")
                .w(px(330.))
                .max_h(px(320.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .gap_1()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().menu_gradient())
                .shadow(tokens.colors().float_shadow())
                .border_1()
                .border_color(tokens.colors().border_subtle)
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .child(rust_i18n::t!("composer.fan_out.title").to_string()),
                )
                .children(rows)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .children(panel.error.clone().map(|error| {
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(tokens.colors().status_error)
                                .child(error)
                        }))
                        .child(div().flex_1())
                        .child(
                            Button::new("fan-out-start")
                                .compact()
                                .disabled(busy || total == 0)
                                .label(
                                    rust_i18n::t!("composer.fan_out.start", count = total)
                                        .to_string(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.start_fan_out(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Ask what is in the composer in a worktree per attempt, and open each
    /// attempt as a tab.
    fn start_fan_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.composer.read(cx).value().trim().to_string();
        let Some(project) = self.target_project.clone() else {
            return;
        };
        let Some(panel) = self.fan_out.as_mut() else {
            return;
        };
        if prompt.is_empty() {
            panel.error = Some(rust_i18n::t!("composer.fan_out.needs_prompt").to_string());
            cx.notify();
            return;
        }
        let attempts = ginka_ui::fan_out::attempts(
            &panel
                .counts
                .iter()
                .map(|(id, _, count)| (id.clone(), *count))
                .collect::<Vec<_>>(),
        );
        panel.busy = true;
        panel.error = None;
        // Unique per fan-out: a second race on the same question must not
        // collide with the branches of the first.
        let prefix = format!(
            "{}-{}",
            ginka_ui::fan_out::branch_prefix(&prompt),
            crate::daemon::now() % 100_000
        );
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { link.fan_out(project, prefix, prompt, attempts).await },
                )
                .await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    Ok((started, failed)) => {
                        this.fan_out = None;
                        if this.picker == Some(Picker::FanOut) {
                            this.picker = None;
                        }
                        this.composer
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        for session in &started {
                            this.tabs
                                .open(ginka_ui::tabs::Tab::Workspace(session.workspace.clone()));
                        }
                        this.persist_tabs();
                        if let Some(first) = started.first() {
                            let workspace = first.workspace.clone();
                            this.sidebar
                                .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
                        }
                        if !failed.is_empty() {
                            tracing::warn!(?failed, "some fan-out attempts did not start");
                        }
                    }
                    Err(error) => {
                        if let Some(panel) = this.fan_out.as_mut() {
                            panel.busy = false;
                            panel.error = Some(error);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Open the comparison of the fan-out the conversation on screen belongs
    /// to, and read each attempt's diff and last answer.
    fn open_compare(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.session.clone() else {
            return;
        };
        let rows = self.sidebar.read(cx).shared_rows();
        let siblings: Vec<SessionRow> = ginka_ui::fan_out::siblings(&rows, &row)
            .into_iter()
            .cloned()
            .collect();
        if siblings.is_empty() {
            return;
        }
        self.comparing = Some(Compare {
            entries: siblings
                .iter()
                .map(|row| CompareEntry {
                    workspace: row.workspace.clone(),
                    title: SharedString::from(row.branch.to_string()),
                    agent: row.agent,
                    state: row.state,
                    added: 0,
                    removed: 0,
                    answer: None,
                })
                .collect(),
            keeping: None,
            merging: None,
            busy: false,
            error: None,
        });
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            for row in siblings {
                let reading = link.clone();
                let asked = row.clone();
                let (totals, answer) = cx
                    .background_spawn(async move {
                        let totals = reading
                            .changes(&asked.workspace, ginka_protocol::ChangeSource::Uncommitted)
                            .await
                            .map(|changes| changes.totals())
                            .unwrap_or((0, 0));
                        let answer = match &asked.session {
                            Some(session) => {
                                let mut transcript = Transcript::new();
                                transcript.extend(&reading.transcript(session, 0).await);
                                transcript
                                    .blocks()
                                    .iter()
                                    .rev()
                                    .find_map(|block| match block {
                                        TranscriptBlock::Assistant { text } => Some(text.clone()),
                                        _ => None,
                                    })
                            }
                            None => None,
                        };
                        (totals, answer)
                    })
                    .await;
                let updated = this.update(cx, |this, cx| {
                    if let Some(compare) = this.comparing.as_mut()
                        && let Some(entry) = compare
                            .entries
                            .iter_mut()
                            .find(|entry| entry.workspace == row.workspace)
                    {
                        entry.added = totals.0;
                        entry.removed = totals.1;
                        entry.answer = Some(answer.unwrap_or_default());
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Keep one attempt: archive the others — Orca's "keep the winner" —
    /// after a second press, and go to it.
    fn keep_attempt(&mut self, workspace: ginka_protocol::WorkspaceId, cx: &mut Context<Self>) {
        let Some(compare) = self.comparing.as_mut() else {
            return;
        };
        if compare.keeping.as_ref() != Some(&workspace) {
            compare.keeping = Some(workspace);
            cx.notify();
            return;
        }
        self.archive_other_attempts(workspace, cx);
    }

    /// Close the comparison on `workspace`, archiving every other attempt.
    fn archive_other_attempts(
        &mut self,
        workspace: ginka_protocol::WorkspaceId,
        cx: &mut Context<Self>,
    ) {
        let Some(compare) = self.comparing.as_ref() else {
            return;
        };
        let others: Vec<_> = compare
            .entries
            .iter()
            .map(|entry| entry.workspace.clone())
            .filter(|other| other != &workspace)
            .collect();
        self.comparing = None;
        self.tabs.retain_workspaces(|open| !others.contains(open));
        self.persist_tabs();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
        let link = self.link.clone();
        self.after_row_change(
            async move {
                for other in others {
                    link.archive_workspace(&other, true).await?;
                }
                Ok(())
            },
            cx,
        );
    }

    /// Merge the winner into the branch the project is on — Orca's last
    /// step — then keep it as *Keep* does. Two presses, like *Keep*; a
    /// refusal stays on screen and nothing is archived.
    fn merge_attempt(
        &mut self,
        workspace: ginka_protocol::WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(compare) = self.comparing.as_mut() else {
            return;
        };
        if compare.busy {
            return;
        }
        if compare.merging.as_ref() != Some(&workspace) {
            compare.merging = Some(workspace);
            compare.keeping = None;
            cx.notify();
            return;
        }
        let Some(entry) = compare
            .entries
            .iter()
            .find(|entry| entry.workspace == workspace)
        else {
            return;
        };
        let message =
            rust_i18n::t!("compare.merge.message", branch = entry.title.as_ref()).to_string();
        compare.busy = true;
        compare.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let target = workspace.clone();
            let result = cx
                .background_spawn(async move { link.merge_workspace(&target, message).await })
                .await;
            this.update_in(cx, |this, _, cx| {
                match result {
                    Ok(_) => this.archive_other_attempts(workspace, cx),
                    Err(error) => {
                        if let Some(compare) = this.comparing.as_mut() {
                            compare.busy = false;
                            compare.merging = None;
                            compare.error = Some(error);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The comparison: an attempt a column — agent, branch, state, diff size
    /// and last answer — with *Open* and *Keep*.
    fn compare_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let compare = self.comparing.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let keeping = compare.keeping.clone();
        let merging = compare.merging.clone();
        let busy = compare.busy;
        let refused = compare.error.clone();
        let count = compare.entries.len();
        let columns: Vec<AnyElement> = compare
            .entries
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, entry)| {
                let open = entry.workspace.clone();
                let keep = entry.workspace.clone();
                let armed = keeping.as_ref() == Some(&entry.workspace);
                let merging_this = merging.as_ref() == Some(&entry.workspace);
                let merge = entry.workspace.clone();
                let state = entry
                    .state
                    .label()
                    .map(|label| label.to_string())
                    .unwrap_or_else(|| rust_i18n::t!("compare.idle").to_string());
                v_flex()
                    .id(("compare", index))
                    .flex_1()
                    .min_w(px(220.))
                    .h_full()
                    .p_3()
                    .gap_2()
                    .rounded(px(tokens.radius.surface))
                    .bg(tokens.colors().bg_surface)
                    .border_1()
                    .border_color(tokens.colors().border_subtle)
                    .overflow_y_scroll()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                entry
                                    .agent
                                    .glyph()
                                    .size_4()
                                    .text_color(tokens.colors().accent),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .text_color(tokens.colors().text_primary)
                                    .truncate()
                                    .child(entry.title.clone()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .child(div().text_color(tokens.colors().text_muted).child(state))
                            .child(chrome::line_counts(entry.added, entry.removed, cx)),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new(("compare-open", index))
                                    .ghost()
                                    .compact()
                                    .label(rust_i18n::t!("compare.open").to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.comparing = None;
                                        this.sidebar.update(cx, |sidebar, cx| {
                                            sidebar.select_workspace(&open, cx)
                                        });
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(("compare-keep", index))
                                    .compact()
                                    .label(if armed {
                                        rust_i18n::t!("compare.keep.confirm").to_string()
                                    } else {
                                        rust_i18n::t!("compare.keep").to_string()
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.keep_attempt(keep.clone(), cx)
                                    })),
                            )
                            .child(
                                Button::new(("compare-merge", index))
                                    .compact()
                                    .disabled(busy)
                                    .label(if merging_this {
                                        rust_i18n::t!("compare.merge.confirm").to_string()
                                    } else {
                                        rust_i18n::t!("compare.merge").to_string()
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.merge_attempt(merge.clone(), window, cx)
                                    })),
                            ),
                    )
                    .child(match entry.answer {
                        None => div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("surface.git.reading").to_string())
                            .into_any_element(),
                        Some(answer) if answer.is_empty() => div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("compare.no_answer").to_string())
                            .into_any_element(),
                        Some(answer) => div()
                            .text_sm()
                            .text_color(tokens.colors().text_secondary)
                            .child(
                                ginka_ui::math::view(("compare-answer", index), &answer)
                                    .style(chrome::answer_style(cx))
                                    .selectable(true),
                            )
                            .into_any_element(),
                    })
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .size_full()
                .p_4()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_sm()
                                .text_color(tokens.colors().text_primary)
                                .child(rust_i18n::t!("compare.title", count = count).to_string()),
                        )
                        .child(
                            Button::new("compare-close")
                                .ghost()
                                .compact()
                                .label(rust_i18n::t!("compare.close").to_string())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comparing = None;
                                    cx.notify();
                                })),
                        ),
                )
                .children(refused.map(|error| {
                    div()
                        .text_xs()
                        .text_color(tokens.colors().status_error)
                        .child(error)
                }))
                .child(
                    h_flex()
                        .id("compare-columns")
                        .flex_1()
                        .min_h_0()
                        .gap_3()
                        .overflow_x_scroll()
                        .children(columns),
                )
                .into_any_element(),
        )
    }

    /// Fork here onto another agent and optionally start its first turn.
    fn fork_from_as(
        &mut self,
        after: u64,
        agent: String,
        model: Option<String>,
        action: ginka_ui::handoff::ForkAction,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let Some(menu) = self.forking.as_mut() else {
            return;
        };
        if menu.busy {
            return;
        }
        menu.busy = true;
        menu.error = None;
        cx.notify();

        let link = self.link.clone();
        let prompt = action.prompt(&rust_i18n::locale());
        cx.spawn(async move |this, cx| {
            let requesting = link.clone();
            let result = cx
                .background_spawn(async move {
                    let fork = requesting
                        .fork_session(&session, after, agent, model)
                        .await
                        .map_err(|error| {
                            rust_i18n::t!("transcript.fork.failed", error = error).to_string()
                        })?;
                    if let Some(prompt) = prompt {
                        requesting
                            .send_message_checked(&fork.id, prompt)
                            .await
                            .map_err(|error| {
                                rust_i18n::t!(
                                    "transcript.fork.send_failed",
                                    session = fork.id.to_string(),
                                    error = error
                                )
                                .to_string()
                            })?;
                    }
                    Ok::<_, String>(fork)
                })
                .await;
            match result {
                Err(error) => {
                    this.update(cx, |this, cx| {
                        if let Some(menu) = this.forking.as_mut() {
                            menu.busy = false;
                            menu.error = Some(error);
                        }
                        cx.notify();
                    })
                    .ok();
                }
                Ok(fork) => {
                    this.update(cx, |this, cx| {
                        this.transcript = Transcript::new();
                        this.transcript_of = None;
                        this.transcript_search = None;
                        this.session_state = Some(fork.state);
                        this.checkpoints.clear();
                        this.rewinding = None;
                        this.forking = None;
                        this.chosen_agent = None;
                        this.chosen_model = None;
                        this.chosen_reasoning_effort = None;
                        this.chosen_service_tier = None;
                        this.chosen_account = None;
                        cx.notify();
                    })
                    .ok();
                    if let Ok(Some(showing)) = pull_rows(&this, &link, cx).await
                        && showing == fork.id
                    {
                        let _ = pull_transcript(&this, &link, showing, cx).await;
                    }
                }
            }
        })
        .detach();
    }

    /// The rule between turns, and the ways to rewind or continue elsewhere.
    ///
    /// A transcript position maps both to a checkpointed working tree and to
    /// the inclusive event range a fork copies. Rewind is confirmed because it
    /// changes files; a fork is additive and can run immediately.
    fn turn_line(
        &self,
        turn: u32,
        seq: u64,
        answer: Option<usize>,
        provenance: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let actions = answer.and_then(|index| match self.transcript.blocks().get(index) {
            Some(TranscriptBlock::Assistant { text }) => {
                Some(self.message_actions(index, "assistant", text, cx))
            }
            _ => None,
        });
        let point = self.session.as_ref().and_then(|row| {
            row.session.as_ref().and_then(|session| {
                ginka_ui::transcript::checkpoint_for_turn(&self.checkpoints, session, turn)
            })
        });
        let checkpoint = point.map(|point| point.id.clone());
        let undo = point
            .filter(|point| point.can_undo)
            .map(|point| point.id.clone());
        let undo_error = self
            .undo_error
            .as_ref()
            .filter(|(id, _)| checkpoint.as_ref() == Some(id))
            .map(|(_, error)| error.clone());
        let asking = self.rewinding == Some(turn);
        let current_agent = self
            .session
            .as_ref()
            .map(|row| row.agent.driver_id())
            .unwrap_or_default();
        let current_model = self.session.as_ref().and_then(|row| row.model.clone());
        let targets = ginka_ui::handoff::model_fork_targets(
            &self.agents,
            current_agent,
            current_model.as_deref(),
        );
        // A fork on the same agent is always there: Claude Code's fork, the
        // same conversation carried on two ways. Other agents and models
        // follow when there are any.
        let has_targets = !current_agent.is_empty();
        let (fork_open, fork_busy, fork_error) = self
            .forking
            .as_ref()
            .filter(|menu| menu.turn == turn && menu.seq == seq)
            .map(|menu| (true, menu.busy, menu.error.clone()))
            .unwrap_or((false, false, None));
        let same_agent_button = (!current_agent.is_empty()).then(|| {
            let id = current_agent.to_string();
            let label = self
                .session
                .as_ref()
                .map(|row| row.agent.label().to_string())
                .unwrap_or_else(|| id.clone());
            Button::new(SharedString::from(format!("fork-{turn}-same")))
                // The toolkit draws a button's hover itself; a second one
                // trips its debug assertion.
                .ghost()
                .disabled(fork_busy)
                .px(px(7.))
                .py(px(2.))
                .rounded(px(tokens.radius.control))
                .text_xs()
                .text_color(tokens.colors().text_primary)
                .when(!fork_busy, |this| {
                    this.cursor_pointer().on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.fork_from(seq, id.clone(), None, cx)
                        }),
                    )
                })
                .child(rust_i18n::t!("transcript.fork.same", agent = label).to_string())
                .into_any_element()
        });
        let mut action_buttons: Vec<AnyElement> = Vec::new();
        for agent in &targets {
            for (action, button_id, label) in [
                (
                    ginka_ui::handoff::ForkAction::SecondOpinion,
                    "review",
                    "transcript.second_opinion",
                ),
                (
                    ginka_ui::handoff::ForkAction::Plan,
                    "plan",
                    "transcript.plan",
                ),
                (
                    ginka_ui::handoff::ForkAction::Build,
                    "build",
                    "transcript.build",
                ),
            ] {
                let id = agent.agent.id.clone();
                let model = agent.model.map(|model| model.id.clone());
                let key = format!("{id}-{}", model.as_deref().unwrap_or("default"));
                action_buttons.push(
                    Button::new(SharedString::from(format!("{button_id}-{turn}-{key}")))
                        // The toolkit draws a button's hover itself; a second
                        // one trips its debug assertion.
                        .ghost()
                        .disabled(fork_busy)
                        .px(px(7.))
                        .py(px(2.))
                        .rounded(px(tokens.radius.control))
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .when(!fork_busy, |this| {
                            this.cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.fork_from_as(seq, id.clone(), model.clone(), action, cx)
                                }))
                        })
                        .child(rust_i18n::t!(label, agent = agent.label()).to_string())
                        .into_any_element(),
                );
            }
        }
        let target_buttons = targets.into_iter().map(|target| {
            let id = target.agent.id.clone();
            let model = target.model.map(|model| model.id.clone());
            let key = format!("{id}-{}", model.as_deref().unwrap_or("default"));
            Button::new(SharedString::from(format!("fork-{turn}-{key}")))
                // The toolkit draws a button's hover itself; a second
                // one trips its debug assertion.
                .ghost()
                .disabled(fork_busy)
                .px(px(7.))
                .py(px(2.))
                .rounded(px(tokens.radius.control))
                .text_xs()
                .text_color(tokens.colors().text_primary)
                .when(!fork_busy, |this| {
                    this.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.fork_from(seq, id.clone(), model.clone(), cx)
                        }))
                })
                .child(target.label())
                .into_any_element()
        });
        h_flex()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap_1()
            .children(actions)
            .children(checkpoint.clone().map(|id| {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!("turn-{turn}")))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(tokens.radius.control))
                            .text_xs()
                            .text_color(if asking {
                                tokens.colors().text_primary
                            } else {
                                tokens.colors().text_muted
                            })
                            .cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_hover()))
                            .tooltip(move |window, cx| {
                                Tooltip::new(rust_i18n::t!("transcript.rewind.hint").to_string())
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.rewinding = (this.rewinding != Some(turn)).then_some(turn);
                                cx.notify();
                            }))
                            .child(if asking {
                                rust_i18n::t!("transcript.rewind.confirm").to_string()
                            } else {
                                rust_i18n::t!("transcript.rewind.label").to_string()
                            }),
                    )
                    .children(asking.then(|| {
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .id(SharedString::from(format!("rewind-{turn}")))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(tokens.radius.control))
                                    .bg(tokens.colors().row_active())
                                    .text_xs()
                                    .text_color(tokens.colors().text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.rewind(id.clone(), cx)
                                    }))
                                    .child(rust_i18n::t!("transcript.rewind.yes").to_string()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("keep-{turn}")))
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(tokens.radius.control))
                                    .text_xs()
                                    .text_color(tokens.colors().text_muted)
                                    .cursor_pointer()
                                    .hover(|this| this.bg(tokens.colors().row_hover()))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.rewinding = None;
                                        cx.notify();
                                    }))
                                    .child(rust_i18n::t!("transcript.rewind.no").to_string()),
                            )
                    }))
            }))
            .children(undo.map(|id| {
                let working = self.undoing.as_ref() == Some(&id);
                Button::new(SharedString::from(format!("undo-turn-{turn}")))
                    .ghost()
                    .disabled(self.undoing.is_some())
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(tokens.radius.control))
                    .text_xs()
                    .tooltip(rust_i18n::t!("transcript.undo.hint").to_string())
                    .on_click(cx.listener(move |this, _, _, cx| this.undo_turn(id.clone(), cx)))
                    .child(div().text_xs().child(if working {
                        rust_i18n::t!("transcript.undo.working").to_string()
                    } else {
                        rust_i18n::t!("transcript.undo.label").to_string()
                    }))
            }))
            .children(undo_error.map(|error| {
                div()
                    .w_full()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(rust_i18n::t!("transcript.undo.failed", error = error).to_string())
            }))
            .children(has_targets.then(|| {
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("fork-menu-{turn}")))
                            // The toolkit draws a button's hover itself; a second
                            // one trips its debug assertion.
                            .ghost()
                            .disabled(fork_busy)
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(tokens.radius.control))
                            .text_xs()
                            .text_color(if fork_open {
                                tokens.colors().text_primary
                            } else {
                                tokens.colors().text_muted
                            })
                            .when(!fork_busy, |this| {
                                this.cursor_pointer()
                                    .tooltip(rust_i18n::t!("transcript.fork.hint").to_string())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.rewinding = None;
                                        this.forking =
                                            if this.forking.as_ref().is_some_and(|menu| {
                                                menu.turn == turn && menu.seq == seq
                                            }) {
                                                None
                                            } else {
                                                Some(ForkMenu {
                                                    turn,
                                                    seq,
                                                    busy: false,
                                                    error: None,
                                                })
                                            };
                                        cx.notify();
                                    }))
                            })
                            .child(div().text_xs().child(if fork_busy {
                                rust_i18n::t!("transcript.fork.working").to_string()
                            } else {
                                rust_i18n::t!("transcript.fork.label").to_string()
                            })),
                    )
                    .children(fork_open.then(|| {
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .children(same_agent_button)
                            .children(target_buttons)
                    }))
                    .children(
                        fork_open.then(|| h_flex().gap_1().flex_wrap().children(action_buttons)),
                    )
                    .children(fork_error.map(|error| {
                        div()
                            .text_xs()
                            .text_color(tokens.colors().status_error)
                            .child(error)
                    }))
            }))
            .children(provenance.map(|provenance| {
                div()
                    .pl_1()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(provenance)
            }))
            .into_any_element()
    }

    /// The line that stands for folded work: a finished turn's, or the older
    /// steps of a long run.
    fn work_heading(&self, heading: Heading, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let (id, label, note, failed, open) = match heading {
            Heading::Work {
                turn,
                end,
                steps,
                failed,
                open,
            } => {
                let seconds = self
                    .transcript
                    .turn_timing(end)
                    .and_then(|timing| timing.seconds);
                let label = match seconds {
                    Some(seconds) => rust_i18n::t!(
                        "transcript.work.for",
                        time = ginka_ui::transcript::duration_label(seconds)
                    ),
                    None => rust_i18n::t!("transcript.work"),
                };
                let mut note = Vec::new();
                match steps {
                    0 => {}
                    1 => note.push(rust_i18n::t!("transcript.work.step").to_string()),
                    _ => {
                        note.push(rust_i18n::t!("transcript.work.steps", count = steps).to_string())
                    }
                }
                let failed = (failed > 0)
                    .then(|| rust_i18n::t!("transcript.work.failed", count = failed).to_string());
                (
                    format!("work-{turn}"),
                    label.to_string(),
                    note.join(" · "),
                    failed,
                    open,
                )
            }
            Heading::SoFar {
                run,
                steps,
                failed,
                open,
            } => (
                format!("so-far-{run}"),
                rust_i18n::t!("transcript.work.so_far").to_string(),
                match steps {
                    0 => String::new(),
                    1 => rust_i18n::t!("transcript.work.step").to_string(),
                    _ => rust_i18n::t!("transcript.work.steps", count = steps).to_string(),
                },
                (failed > 0)
                    .then(|| rust_i18n::t!("transcript.work.failed", count = failed).to_string()),
                open,
            ),
            Heading::Earlier { run, hidden } => (
                format!("earlier-{run}"),
                rust_i18n::t!("transcript.work.earlier", count = hidden).to_string(),
                String::new(),
                None,
                false,
            ),
        };
        // What the turn was made of, before how long it took: the same icons
        // its steps carry, overlapping like a hand of cards.
        let tiles: Vec<AnyElement> = match heading {
            Heading::Work { end, .. } => ginka_ui::work::kinds(self.transcript.blocks(), end)
                .into_iter()
                .take(4)
                .enumerate()
                .map(|(at, kind)| {
                    chrome::icon_tile(step_icon(kind), cx)
                        .when(at > 0, |this| this.ml(px(-7.)))
                        // Opaque, or each one shows the edge of the last.
                        .bg(tokens.colors().tile())
                        .into_any_element()
                })
                .collect(),
            Heading::SoFar { .. } | Heading::Earlier { .. } => Vec::new(),
        };
        let button = Button::new(SharedString::from(id))
            .ghost()
            .compact()
            .h(px(32.))
            .ml(px(-6.))
            .px(px(6.))
            .rounded(px(tokens.radius.control))
            .on_click(cx.listener(move |this, _, _, cx| {
                match heading {
                    Heading::Work { turn, .. } => {
                        if !this.work_opened.turns.remove(&turn) {
                            this.work_opened.turns.insert(turn);
                        }
                    }
                    Heading::SoFar { run, .. } => {
                        if !this.work_opened.runs.remove(&run) {
                            this.work_opened.runs.insert(run);
                        }
                    }
                    Heading::Earlier { run, .. } => {
                        this.work_opened.runs.insert(run);
                    }
                }
                this.work_stale = true;
                // The line that was pressed stays where it is: following the
                // foot would scroll it away as the steps open under it.
                this.transcript_list.pause_following_tail();
                cx.notify();
            }))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .children((!tiles.is_empty()).then(|| {
                        // Said outright: margins that pull back are not
                        // counted in the width a row asks for.
                        let width = 24. + 17. * (tiles.len() - 1) as f32;
                        h_flex().w(px(width)).flex_shrink_0().mr_1().children(tiles)
                    }))
                    .text_size(px(STEP_SIZE))
                    .line_height(px(STEP_LINE))
                    .text_color(tokens.colors().text_secondary)
                    .child(label)
                    .when(!note.is_empty(), |this| {
                        this.child(
                            div()
                                .text_color(tokens.colors().text_muted)
                                .child(format!("· {note}")),
                        )
                    })
                    .children(failed.map(|failed| chrome::pill(failed, Tone::Failed, cx)))
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size_3()
                        .text_color(tokens.colors().text_muted),
                    ),
            );
        h_flex()
            .w_full()
            .when(!matches!(heading, Heading::Earlier { .. }), |this| {
                this.mb_3()
            })
            .child(button)
            .into_any_element()
    }

    /// One step: a line that says what was done to what, and its output under
    /// it once the reader asks.
    fn step(&self, index: usize, step: Step<'_>, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let font = cx.theme_mono_font();
        let icon = match step.kind {
            "run" | "edit" | "search" | "thinking" | ginka_ui::transcript::ALLOWED => {
                step_icon(step.kind)
            }
            _ if ginka_ui::work::is_path(&step.title) => Icon::new(IconName::File),
            kind => step_icon(kind),
        };
        let verb = match step.kind {
            "run" => Some(if step.running {
                rust_i18n::t!("transcript.step.running")
            } else {
                rust_i18n::t!("transcript.step.run")
            }),
            "edit" => Some(if step.running {
                rust_i18n::t!("transcript.step.editing")
            } else {
                rust_i18n::t!("transcript.step.edit")
            }),
            "search" => Some(if step.running {
                rust_i18n::t!("transcript.step.searching")
            } else {
                rust_i18n::t!("transcript.step.search")
            }),
            "thinking" => Some(rust_i18n::t!("transcript.step.thought")),
            ginka_ui::transcript::ALLOWED => Some(rust_i18n::t!("transcript.allowed")),
            // These titles say what was done themselves, or only name a file.
            _ => None,
        };
        let thought = step.kind == "thinking";
        // A thought of one line is all on its own line already.
        let output = step
            .output
            .map(str::trim)
            .filter(|output| !output.is_empty() && !(thought && *output == step.title));
        let open = self.work_opened.steps.contains(&index) && output.is_some();
        let opens = output.is_some();
        let line = h_flex()
            .w_full()
            .gap_2()
            .items_center()
            .text_size(px(STEP_SIZE))
            .line_height(px(STEP_LINE))
            .child(if step.running {
                // In the icon's own box, so the words do not move when the
                // step is done.
                div()
                    .size(px(14.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Spinner::new()
                            .xsmall()
                            .color(tokens.colors().status_working),
                    )
                    .into_any_element()
            } else {
                icon.size(px(14.))
                    .flex_shrink_0()
                    .text_color(tokens.colors().text_muted)
                    .into_any_element()
            })
            .children(verb.map(|verb| {
                div()
                    .flex_shrink_0()
                    .text_color(tokens.colors().text_secondary)
                    .child(verb.to_string())
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(tokens.colors().text_muted)
                    .child(step.title),
            )
            .when(step.failed, |this| {
                this.child(chrome::pill(
                    rust_i18n::t!("transcript.step.failed").to_string(),
                    Tone::Failed,
                    cx,
                ))
            })
            .when(opens, |this| {
                this.child(
                    Icon::new(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size_3()
                    .flex_shrink_0()
                    .text_color(tokens.colors().text_muted),
                )
            });
        v_flex()
            .w_full()
            .child(
                Button::new(SharedString::from(format!("step-{index}")))
                    .ghost()
                    .compact()
                    .disabled(!opens)
                    .w_full()
                    .h(px(28.))
                    .ml(px(-6.))
                    .px(px(6.))
                    .justify_start()
                    .rounded(px(tokens.radius.control))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.work_opened.steps.remove(&index) {
                            this.work_opened.steps.insert(index);
                        }
                        // The block's own height changed, so the list
                        // measures again from here.
                        this.transcript.touch(index);
                        this.transcript_list.pause_following_tail();
                        cx.notify();
                    }))
                    .child(line),
            )
            .children(output.filter(|_| open).map(|output| {
                let copied = output.to_string();
                chrome::card(cx)
                    .relative()
                    .w_auto()
                    .ml(px(22.))
                    .my_1()
                    .px_3()
                    .py(px(9.))
                    .when(step.failed, |this| {
                        this.bg(tokens.colors().wash(tokens.colors().status_error))
                    })
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(tokens.colors().text_secondary)
                    .when(!thought, |this| this.font_family(font))
                    // Bounded: a tool that printed a megabyte must not push
                    // the conversation off the screen.
                    .child(div().pr_6().child(head_of(output, 24)))
                    .child(
                        div().absolute().top(px(5.)).right(px(5.)).child(
                            Button::new(("copy-step", index))
                                .ghost()
                                .xsmall()
                                .icon(
                                    Icon::new(IconName::Copy)
                                        .text_color(tokens.colors().text_muted),
                                )
                                .tooltip(rust_i18n::t!("transcript.step.copy").to_string())
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                                }),
                        ),
                    )
            }))
            .into_any_element()
    }

    /// The files a finished turn changed, and the way to look at them.
    fn changed_files_card(&self, end: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        const SHOWN: usize = 5;
        let row = self.session.as_ref()?;
        let files = ginka_ui::work::changed_files(self.transcript.blocks(), end, &row.path);
        if files.is_empty() {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let font = cx.theme_mono_font();
        let hidden = files.len().saturating_sub(SHOWN);
        let title = match files.len() {
            1 => rust_i18n::t!("transcript.files.one").to_string(),
            count => rust_i18n::t!("transcript.files.many", count = count).to_string(),
        };
        Some(
            chrome::tray(cx)
                .child(
                    chrome::tray_head(title, cx).child(
                        Button::new(("review-turn", end))
                            .ghost()
                            .small()
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(px(STEP_LINE))
                                    .child(rust_i18n::t!("transcript.files.review").to_string()),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_surface(ginka_ui::surface::Surface::Git, cx)
                            })),
                    ),
                )
                .child(chrome::card(cx).p_1().children(
                    files.into_iter().take(SHOWN).enumerate().map(|(at, path)| {
                        let (folder, name) = match path.rsplit_once('/') {
                            Some((folder, name)) => (format!("{folder}/"), name.to_string()),
                            None => (String::new(), path.clone()),
                        };
                        Button::new(SharedString::from(format!("turn-file-{end}-{at}")))
                            .ghost()
                            .compact()
                            .w_full()
                            .h(px(28.))
                            .px(px(8.))
                            .justify_start()
                            .rounded(px(tokens.radius.control))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_file(path.clone(), window, cx)
                            }))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .items_center()
                                    .font_family(font.clone())
                                    .text_xs()
                                    .line_height(px(STEP_LINE))
                                    .child(
                                        Icon::new(IconName::File)
                                            .size(px(13.))
                                            .mr_2()
                                            .flex_shrink_0()
                                            .text_color(tokens.colors().text_muted),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(tokens.colors().text_muted)
                                            .child(folder),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(tokens.colors().text_primary)
                                            .child(name),
                                    ),
                            )
                    }),
                ))
                .when(hidden > 0, |this| {
                    this.child(
                        div()
                            .px(px(10.))
                            .pt(px(6.))
                            .pb(px(4.))
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(
                                rust_i18n::t!("transcript.files.more", count = hidden).to_string(),
                            ),
                    )
                })
                .into_any_element(),
        )
    }

    /// Bring one surface on screen, opening the panel that holds it.
    fn show_surface(&mut self, surface: ginka_ui::surface::Surface, cx: &mut Context<Self>) {
        // A surface nobody can see is not shown: opening the panel is part of
        // showing what is in it.
        if !self.layout.is_open(Panel::RightPanel) {
            self.toggle(Panel::RightPanel, cx);
        }
        self.surfaces
            .update(cx, |surfaces, cx| surfaces.show(surface, cx));
    }

    /// The latest provider-neutral task snapshot for the current turn.
    fn task_card(&self, items: &[ginka_protocol::TaskItem], cx: &App) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let (completed, total) = ginka_ui::transcript::task_progress(items);

        let share = completed as f32 / total.max(1) as f32;
        chrome::tray(cx)
            .child(
                chrome::tray_head(rust_i18n::t!("transcript.tasks").to_string(), cx)
                    .child(
                        div()
                            .w(px(72.))
                            .h(px(4.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(tokens.colors().row_active())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(share))
                                    .rounded_full()
                                    .bg(tokens.colors().primary_fill()),
                            ),
                    )
                    .child(
                        div()
                            .pr(px(4.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(format!("{completed}/{total}")),
                    ),
            )
            .child(
                chrome::card(cx)
                    .px_3()
                    .py_2p5()
                    .gap_2()
                    .children(items.iter().map(|item| {
                        let done = item.status == TaskStatus::Completed;
                        let dropped = item.status == TaskStatus::Cancelled;
                        // A shape as well as a colour for each: a ring, a
                        // turning one, a filled tick and a cross (§6.4).
                        let mark = div()
                            .size(px(15.))
                            .mt(px(2.5))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full();
                        let mark = match item.status {
                            TaskStatus::Pending => {
                                mark.border_1().border_color(tokens.colors().text_muted)
                            }
                            TaskStatus::InProgress => mark.child(
                                Spinner::new()
                                    .xsmall()
                                    .color(tokens.colors().status_working),
                            ),
                            TaskStatus::Completed => mark.bg(tokens.colors().primary_fill()).child(
                                Icon::new(IconName::Check)
                                    .size(px(10.))
                                    .text_color(tokens.colors().bg_window_opaque()),
                            ),
                            TaskStatus::Cancelled => mark.child(
                                Icon::new(IconName::Close)
                                    .size(px(11.))
                                    .text_color(tokens.colors().text_muted),
                            ),
                        };
                        h_flex()
                            .w_full()
                            .gap_2p5()
                            .items_start()
                            .text_size(px(13.))
                            .line_height(px(STEP_LINE))
                            .child(mark)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(if done || dropped {
                                        tokens.colors().text_muted
                                    } else {
                                        tokens.colors().text_primary
                                    })
                                    .when(dropped, |this| this.line_through())
                                    .child(item.label.clone()),
                            )
                    })),
            )
            .into_any_element()
    }

    /// One delegated run, with its newest work kept under the row that spawned it.
    fn subagent_card(
        &self,
        title: &str,
        steps: &[ginka_protocol::SubagentStep],
        summary: Option<&str>,
        is_error: bool,
        cx: &App,
    ) -> AnyElement {
        const VISIBLE_STEPS: usize = 12;

        let tokens = Tokens::global(cx).clone();
        let hidden = steps.len().saturating_sub(VISIBLE_STEPS);
        let shown = steps.iter().skip(hidden);
        let state = if summary.is_none() {
            (rust_i18n::t!("transcript.subagent.running"), Tone::Working)
        } else if is_error {
            (rust_i18n::t!("transcript.subagent.failed"), Tone::Failed)
        } else {
            (rust_i18n::t!("transcript.subagent.completed"), Tone::Done)
        };
        let said = summary.is_some_and(|summary| !summary.is_empty());

        chrome::tray(cx)
            .child(
                h_flex()
                    .w_full()
                    .min_h(px(32.))
                    .pl(px(10.))
                    .pr(px(6.))
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(STEP_SIZE))
                            .font_medium()
                            .text_color(tokens.colors().text_secondary)
                            .child(rust_i18n::t!("transcript.subagent").to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(STEP_SIZE))
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(title.to_string()),
                    )
                    .child(chrome::pill(state.0.to_string(), state.1, cx)),
            )
            .children((said || !steps.is_empty()).then(|| {
                chrome::card(cx)
                    .when(!steps.is_empty(), |this| {
                        this.child(
                            v_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_1p5()
                                .children((hidden > 0).then(|| {
                                    div()
                                        .text_size(px(STEP_SIZE))
                                        .text_color(tokens.colors().text_muted)
                                        .child(
                                            rust_i18n::t!(
                                                "transcript.subagent.earlier",
                                                count = hidden
                                            )
                                            .to_string(),
                                        )
                                }))
                                .children(shown.map(|step| {
                                    let icon = |icon: IconName, color| {
                                        Icon::new(icon)
                                            .size(px(12.))
                                            .text_color(color)
                                            .into_any_element()
                                    };
                                    let mark = match step.status {
                                        Some(SubagentStepStatus::Running) => Spinner::new()
                                            .xsmall()
                                            .color(tokens.colors().status_working)
                                            .into_any_element(),
                                        Some(SubagentStepStatus::Completed) => {
                                            icon(IconName::Check, tokens.colors().text_muted)
                                        }
                                        Some(SubagentStepStatus::Failed) => {
                                            icon(IconName::Close, tokens.colors().status_error)
                                        }
                                        None => {
                                            icon(IconName::ChevronRight, tokens.colors().text_muted)
                                        }
                                    };
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .items_start()
                                        .child(
                                            div()
                                                .w(px(14.))
                                                .h(px(18.))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(mark),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_size(px(STEP_SIZE))
                                                .line_height(px(18.))
                                                .text_color(tokens.colors().text_secondary)
                                                .child(step.text.clone()),
                                        )
                                })),
                        )
                    })
                    .children(
                        summary
                            .filter(|summary| !summary.is_empty())
                            .map(|summary| {
                                div()
                                    .w_full()
                                    .px_3()
                                    .py_2()
                                    .when(!steps.is_empty(), |this| {
                                        this.border_t_1()
                                            .border_color(tokens.colors().border_subtle)
                                    })
                                    .text_size(px(STEP_SIZE))
                                    .line_height(px(18.))
                                    .text_color(if is_error {
                                        tokens.colors().status_error
                                    } else {
                                        tokens.colors().text_secondary
                                    })
                                    .child(summary.to_string())
                            }),
                    )
            }))
            .into_any_element()
    }

    /// The tickets agents raised in this workspace, as cards: what each is,
    /// why it was raised, and one click to start it in its own session.
    fn ticket_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tickets.is_empty() && self.ticket_error.is_none() {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let busy = self.ticket_busy.clone();
        let cards = self
            .tickets
            .iter()
            .map(|ticket| {
                let start_id = ticket.id.clone();
                let dismiss_id = ticket.id.clone();
                let starting = busy.as_deref() == Some(ticket.id.as_str());
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(
                        div().pt(px(2.)).child(
                            Icon::new(IconName::SquareTerminal)
                                .size_3p5()
                                .text_color(tokens.colors().text_secondary),
                        ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tokens.colors().text_primary)
                                    .child(ticket.title.clone()),
                            )
                            .when(!ticket.summary.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_secondary)
                                        .child(ticket.summary.clone()),
                                )
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("ticket-start-{start_id}")))
                            .primary()
                            .compact()
                            .loading(starting)
                            .disabled(busy.is_some())
                            .label(rust_i18n::t!("composer.tickets.start").to_string())
                            .tooltip(rust_i18n::t!("composer.tickets.start_tooltip").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.start_ticket(start_id.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("ticket-dismiss-{dismiss_id}")))
                            .ghost()
                            .compact()
                            .disabled(starting)
                            .tooltip(rust_i18n::t!("composer.tickets.dismiss").to_string())
                            .child(Icon::new(IconName::Close).size_3())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismiss_ticket(dismiss_id.clone(), cx)
                            })),
                    )
            })
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().bg_surface)
                .border_1()
                .border_color(tokens.colors().border_subtle)
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .child(
                            rust_i18n::t!("composer.tickets.title", count = self.tickets.len())
                                .to_string(),
                        ),
                )
                .children(cards)
                .children(self.ticket_error.clone().map(|error| {
                    div()
                        .text_xs()
                        .text_color(tokens.colors().status_error)
                        .child(error)
                }))
                .into_any_element(),
        )
    }

    /// Says over the composer that this worktree has not been set up, because
    /// the commands for it have not been allowed.
    fn setup_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.session.as_ref()?.workspace.clone();
        let setup = ginka_ui::setup::awaited(&self.setups, &workspace).next()?;
        let project = workspace.parts()?.0;
        let folder = setup.folder.clone();
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        let (title, note) = match (&setup.problem, setup.commands.first()) {
            (None, Some(command)) => ("setup.waiting", command.clone()),
            _ => (
                "setup.waiting.problem",
                setup.problem.clone().unwrap_or_default(),
            ),
        };
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .items_center()
                .rounded(px(tokens.radius.surface))
                .bg(colors.bg_surface)
                .border_1()
                .border_color(colors.border_subtle)
                .child(
                    Icon::empty()
                        .path(ginka_ui::assets::icon::HAMMER)
                        .size_3p5()
                        .text_color(colors.text_secondary),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(colors.text_primary)
                        .child(rust_i18n::t!(title).to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(colors.text_muted)
                        .child(note),
                )
                .child(
                    Button::new("setup-review")
                        .primary()
                        .compact()
                        .label(rust_i18n::t!("setup.review").to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_setup(project.clone(), Some(folder.clone()), window, cx)
                        })),
                )
                .child(
                    Button::new("setup-skip")
                        .ghost()
                        .compact()
                        .tooltip(rust_i18n::t!("setup.skip").to_string())
                        .child(Icon::new(IconName::Close).size_3())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.skip_setup(workspace.clone(), cx)
                        })),
                )
                .into_any_element(),
        )
    }

    /// The editable FIFO shown above the composer while a turn is active.
    fn queue_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.queued_messages.is_empty() && self.queue_error.is_none() {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let count = self.queued_messages.len();
        let paused = self.queue_paused;
        let rows = self
            .queued_messages
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, message)| {
                let send_id = message.id;
                let edit_id = message.id;
                let edit_text = message.text.clone();
                let remove_id = message.id;
                let earlier_id = message.id;
                let later_id = message.id;
                let sent = message.sent;
                let row = h_flex()
                    .w_full()
                    .min_h(px(42.))
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .w(px(18.))
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(format!("{}", index + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .child(message.text),
                    )
                    .child(
                        Button::new(SharedString::from(format!("queue-interrupt-{send_id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("composer.queue.interrupt").to_string())
                            .tooltip(rust_i18n::t!("composer.queue.interrupt_tooltip").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.queue_op(
                                    move |link, session| async move {
                                        link.interrupt_with_queued(&session, send_id).await
                                    },
                                    cx,
                                )
                            })),
                    );
                // With the agent: it cannot be changed any more, only forced.
                if sent {
                    return row.child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("composer.queue.sent").to_string()),
                    );
                }
                row.child(
                    Button::new(SharedString::from(format!("queue-now-{send_id}")))
                        .ghost()
                        .compact()
                        .disabled(!self.queue_can_send_now)
                        .label(rust_i18n::t!("composer.queue.send_now").to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.send_queued_message_now(send_id, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("queue-earlier-{earlier_id}")))
                        .ghost()
                        .compact()
                        .disabled(index == 0)
                        .tooltip(rust_i18n::t!("composer.queue.earlier").to_string())
                        .child(Icon::new(IconName::ArrowUp).size_3())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.move_queued_message(earlier_id, index.saturating_sub(1) as u32, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("queue-later-{later_id}")))
                        .ghost()
                        .compact()
                        .disabled(index + 1 >= count)
                        .tooltip(rust_i18n::t!("composer.queue.later").to_string())
                        .child(Icon::new(IconName::ArrowDown).size_3())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.move_queued_message(later_id, (index + 1) as u32, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("queue-edit-{edit_id}")))
                        .ghost()
                        .compact()
                        .label(rust_i18n::t!("composer.queue.edit").to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_queued_message(edit_id, edit_text.clone(), window, cx)
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!("queue-remove-{remove_id}")))
                        .ghost()
                        .compact()
                        .label(rust_i18n::t!("composer.queue.remove").to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_queued_message(remove_id, cx)
                        })),
                )
            })
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().bg_surface)
                .border_1()
                .border_color(tokens.colors().border_subtle)
                // A refused prompt is said here too, with nothing queued.
                .children((count > 0 || paused).then(|| {
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(tokens.colors().text_secondary)
                                .child(
                                    rust_i18n::t!("composer.queue.title", count = count)
                                        .to_string(),
                                ),
                        )
                        .when(paused, |this| {
                            this.child(
                                div()
                                    .px_1p5()
                                    .rounded(px(tokens.radius.mark))
                                    .bg(tokens.colors().status_attention.opacity(0.18))
                                    .text_xs()
                                    .text_color(tokens.colors().status_attention)
                                    .child(
                                        match self
                                            .queue_resume_at
                                            .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
                                        {
                                            // A limit's hold says when it lets go,
                                            // so the reader can leave it to it.
                                            Some(at) => rust_i18n::t!(
                                                "composer.queue.resumes_at",
                                                at = at
                                                    .with_timezone(&chrono::Local)
                                                    .format("%H:%M")
                                                    .to_string()
                                            )
                                            .to_string(),
                                            None => {
                                                rust_i18n::t!("composer.queue.held").to_string()
                                            }
                                        },
                                    ),
                            )
                        })
                        .child(
                            Button::new("queue-pause")
                                .ghost()
                                .compact()
                                .label(if paused {
                                    rust_i18n::t!("composer.queue.resume").to_string()
                                } else {
                                    rust_i18n::t!("composer.queue.pause").to_string()
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.queue_op(
                                        move |link, session| async move {
                                            link.set_queue_paused(&session, !paused).await
                                        },
                                        cx,
                                    )
                                })),
                        )
                        .child(
                            Button::new("queue-clear")
                                .ghost()
                                .compact()
                                .label(rust_i18n::t!("composer.queue.clear").to_string())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.queue_op(
                                        |link, session| async move {
                                            link.clear_queue(&session).await
                                        },
                                        cx,
                                    )
                                })),
                        )
                }))
                .children(rows)
                .children(self.queue_error.clone().map(|error| {
                    div()
                        .text_xs()
                        .text_color(tokens.colors().status_error)
                        .child(error)
                }))
                .into_any_element(),
        )
    }

    /// The composer: a card holding the input, what will run it, and the way
    /// to send or stop it.
    ///
    /// One card rather than a row of controls beside a field. The prompt is
    /// the thing being written, so it gets the width; everything that decides
    /// what happens to it sits underneath, where it is legible without
    /// competing with the text.
    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Copied out: the pickers and chips below need `cx` mutably to bind
        // their listeners, and a borrow of the theme held across that is a
        // borrow held across the whole composer.
        let tokens = Tokens::global(cx).clone();
        let working = self.is_working();
        let awaiting_input = self.session_state == Some(SessionState::AwaitingInput);
        let accepts_attachments = self.accepts_attachments();
        let primary_action = ginka_ui::composer::primary_action(
            working,
            self.composer.read(cx).value().as_ref(),
            !awaiting_input && !self.attachments.is_empty(),
        );
        let ready = ginka_ui::composer::ready_to_send(
            self.composer.read(cx).value().as_ref(),
            !awaiting_input && !self.attachments.is_empty(),
        );
        let completions = match self.picker {
            Some(
                kind @ (Picker::Command | Picker::Mention | Picker::Skill | Picker::PullRequest),
            ) => self.picker_flyout(kind, cx),
            _ => None,
        };
        let model_chip = self.model_chip_button(cx);
        let model_flyout = match self.picker {
            Some(Picker::Model) => self.model_picker_panel(cx),
            _ => None,
        }
        .map(row_flyout);
        let tier_chip = self
            .service_tier_chip_button(cx)
            .map(|chip| self.picker_host(Picker::ServiceTier, chip, cx));
        let access_chip = self.access_chip_button(cx);
        let agent_chip = self.picker_host(Picker::Agent, self.agent_chip_button(cx), cx);
        let account_chip = self
            .account_chip_button(cx)
            .map(|chip| self.picker_host(Picker::Account, chip, cx));
        let usage_chip = self.usage_chip_button(cx);
        let compact_chip = self.compact_context_button(cx);
        let queue_panel = self.queue_panel(cx);
        let ticket_panel = self.ticket_panel(cx);
        let setup_panel = self.setup_panel(cx);
        let side_chat = self
            .side_chat_banner(cx)
            .into_iter()
            .chain(self.side_chat_card(cx))
            .collect::<Vec<_>>();
        let prompt_editing = self.editing_prompt.map(|_| {
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .child(rust_i18n::t!("composer.prompt.editing").to_string()),
                )
                .child(
                    Button::new("cancel-prompt-edit")
                        .ghost()
                        .compact()
                        .label(rust_i18n::t!("composer.queue.cancel").to_string())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.cancel_prompt_edit(window, cx)),
                        ),
                )
                .into_any_element()
        });
        let queue_editing = self.editing_queued_message.map(|_| {
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .child(rust_i18n::t!("composer.queue.editing").to_string()),
                )
                .child(
                    Button::new("cancel-queue-edit")
                        .ghost()
                        .compact()
                        .label(rust_i18n::t!("composer.queue.cancel").to_string())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.cancel_queued_edit(window, cx)),
                        ),
                )
        });
        let attachment_chips = self
            .attachments
            .iter()
            .map(|attachment| {
                let open_reference = attachment.attachment.reference.clone();
                let remove_reference = attachment.attachment.reference.clone();
                let name = attachment.attachment.name.clone();
                let content = h_flex()
                    .gap_1()
                    .items_center()
                    .children(attachment.preview.clone().map(|preview| {
                        div()
                            .size(px(36.))
                            .rounded(px(tokens.radius.control))
                            .overflow_hidden()
                            .child(img(preview).size_full().object_fit(ObjectFit::Cover))
                    }))
                    .child(div().max_w(px(180.)).truncate().text_xs().child(name));
                let content = if attachment.preview.is_some() {
                    Button::new(SharedString::from(format!(
                        "annotate-attachment-{open_reference}"
                    )))
                    .ghost()
                    .compact()
                    .tooltip(rust_i18n::t!("composer.markup.open").to_string())
                    .child(content)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_image_markup(&open_reference, window, cx)
                    }))
                    .into_any_element()
                } else {
                    content.into_any_element()
                };
                h_flex()
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .bg(tokens.colors().row_hover())
                    .child(content)
                    .child(
                        Button::new(SharedString::from(format!(
                            "remove-attachment-{remove_reference}"
                        )))
                        .ghost()
                        .compact()
                        .icon(IconName::Close)
                        .tooltip(rust_i18n::t!("composer.attachment.remove").to_string())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_attachment(&remove_reference, cx)
                        })),
                    )
            })
            .collect::<Vec<_>>();
        let attachment_error = self.attachment_error.clone();

        v_flex()
            .w_full()
            .max_w(px(COLUMN_MEASURE))
            .mx_auto()
            .px_4()
            .pb_3()
            .gap_2()
            .relative()
            .children(completions)
            .children(setup_panel)
            .children(ticket_panel)
            .children(side_chat)
            .children(queue_panel)
            .child(
                chrome::tray(cx)
                    .child(
                        chrome::card(cx)
                            .px(px(COMPOSER_INSET))
                            .pt(px(12.))
                            .pb(px(8.))
                            .gap(px(10.))
                            .border_1()
                            // The border carries the focus, so the field inside needs
                            // no chrome of its own.
                            .border_color(if self.composer_focused {
                                tokens.colors().accent.opacity(0.55)
                            } else {
                                gpui::transparent_black()
                            })
                            // The drop itself is taken by the whole conversation
                            // column (see `center`); the card only lights up.
                            .when(accepts_attachments, |this| {
                                this.drag_over::<ExternalPaths>(|this, _, _, cx| {
                                    this.border_color(Tokens::global(cx).colors().accent)
                                })
                            })
                            .key_context("Composer")
                            .on_action(cx.listener(Self::paste_attachments))
                            .on_action(cx.listener(Self::on_stash_prompt))
                            .capture_action(cx.listener(
                                |this, _: &gpui_component::input::MoveUp, window, cx| {
                                    if !this.move_highlight(true, cx) {
                                        this.recall_prompt(true, window, cx);
                                    }
                                },
                            ))
                            .capture_action(cx.listener(
                                |this, _: &gpui_component::input::MoveDown, window, cx| {
                                    if !this.move_highlight(false, cx) {
                                        this.recall_prompt(false, window, cx);
                                    }
                                },
                            ))
                            .capture_action(cx.listener(
                                |this, _: &gpui_component::input::IndentInline, window, cx| {
                                    this.take_suggestion(window, cx);
                                },
                            ))
                            .capture_action(cx.listener(
                                |this, _: &gpui_component::input::MoveRight, window, cx| {
                                    this.take_suggestion(window, cx);
                                },
                            ))
                            .capture_action(cx.listener(
                                |this, _: &gpui_component::input::Escape, window, cx| {
                                    if this.suggestion(cx).is_some() {
                                        this.suggested = None;
                                        cx.stop_propagation();
                                        cx.notify();
                                    } else if this.picker.is_some() {
                                        this.picker = None;
                                        this.composer.read(cx).focus_handle(cx).focus(window, cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                },
                            ))
                            .children((!attachment_chips.is_empty()).then(|| {
                                h_flex()
                                    .w_full()
                                    .gap_1()
                                    .flex_wrap()
                                    .children(attachment_chips)
                            }))
                            .children(attachment_error.map(|error| {
                                div()
                                    .w_full()
                                    .text_xs()
                                    .text_color(tokens.colors().status_error)
                                    .child(
                                        rust_i18n::t!("composer.attachment.failed", error = error)
                                            .to_string(),
                                    )
                            }))
                            .children(prompt_editing)
                            .children(queue_editing)
                            .child(
                                Textarea::new(&self.composer)
                                    .appearance(false)
                                    .text_size(px(PROSE_SIZE)),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new("attach-files")
                                            .ghost()
                                            .compact()
                                            .disabled(self.attachment_busy || awaiting_input)
                                            .tooltip(if self.attachment_busy {
                                                rust_i18n::t!("composer.attachment.uploading")
                                                    .to_string()
                                            } else {
                                                rust_i18n::t!("composer.attachment.add").to_string()
                                            })
                                            .child(
                                                Icon::empty()
                                                    .path(ginka_ui::assets::icon::PAPERCLIP)
                                                    .size_4()
                                                    .text_color(tokens.colors().text_muted),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.choose_attachments(window, cx)
                                            })),
                                    )
                                    .when(self.can_fan_out(), |this| {
                                        this.child(
                                            self.picker_host(
                                                Picker::FanOut,
                                                Button::new("fan-out")
                                                    .ghost()
                                                    .compact()
                                                    .tooltip(
                                                        rust_i18n::t!("composer.fan_out")
                                                            .to_string(),
                                                    )
                                                    .child(
                                                        Icon::new(IconName::LayoutDashboard)
                                                            .size_4()
                                                            .text_color(
                                                                if self.picker
                                                                    == Some(Picker::FanOut)
                                                                {
                                                                    tokens.colors().accent
                                                                } else {
                                                                    tokens.colors().text_muted
                                                                },
                                                            ),
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_fan_out(cx)
                                                    })),
                                                cx,
                                            ),
                                        )
                                    })
                                    // The chips wrap onto a second line, right
                                    // aligned, rather than running out of a narrow
                                    // column and under whatever sits beside it.
                                    .child(
                                        h_flex()
                                            .relative()
                                            .flex_1()
                                            .min_w_0()
                                            .flex_wrap()
                                            .justify_end()
                                            .items_center()
                                            .gap_0p5()
                                            .children(model_flyout)
                                            .children(model_chip)
                                            .children(tier_chip)
                                            .children(access_chip)
                                            .child(agent_chip)
                                            .children(account_chip)
                                            .children(usage_chip)
                                            .children(compact_chip)
                                            .child(
                                                if primary_action
                                                    == ginka_ui::composer::PrimaryAction::Stop
                                                {
                                                    // With no follow-up waiting, stopping is the
                                                    // one useful action on a running turn. As
                                                    // soon as there is a draft this place turns
                                                    // back into Send for steer-or-queue.
                                                    div()
                                                        .id("stop")
                                                        .ml_1p5()
                                                        .size(px(28.))
                                                        .rounded_full()
                                                        .bg(tokens.colors().bg_raised)
                                                        .border_1()
                                                        .border_color(tokens.colors().border_strong)
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .cursor_pointer()
                                                        .hover(|this| {
                                                            this.bg(tokens.colors().row_active())
                                                        })
                                                        .tooltip(|window, cx| {
                                                            Tooltip::new(
                                                                rust_i18n::t!("composer.stop")
                                                                    .to_string(),
                                                            )
                                                            .build(window, cx)
                                                        })
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.stop(cx)
                                                        }))
                                                        .child(
                                                            div()
                                                                .size(px(9.))
                                                                .rounded(px(2.5))
                                                                .bg(tokens.colors().text_primary),
                                                        )
                                                        .into_any_element()
                                                } else {
                                                    div()
                                                        .id("send")
                                                        .ml_1p5()
                                                        .size(px(28.))
                                                        .rounded_full()
                                                        .map(|this| match ready {
                                                            true => this.bg(tokens
                                                                .colors()
                                                                .primary_gradient()),
                                                            false => this
                                                                .bg(tokens.colors().row_active()),
                                                        })
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .when(ready, |this| {
                                                            this.cursor_pointer().hover(|this| {
                                                                this.bg(tokens
                                                                    .colors()
                                                                    .primary_hover())
                                                            })
                                                        })
                                                        .tooltip(|window, cx| {
                                                            Tooltip::new(
                                                                rust_i18n::t!("composer.send")
                                                                    .to_string(),
                                                            )
                                                            .build(window, cx)
                                                        })
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.submit(window, cx)
                                                            },
                                                        ))
                                                        .child(
                                                            Icon::new(IconName::ArrowUp)
                                                                .size_4()
                                                                .text_color(if ready {
                                                                    tokens
                                                                        .colors()
                                                                        .bg_window_opaque()
                                                                } else {
                                                                    tokens.colors().text_muted
                                                                }),
                                                        )
                                                        .into_any_element()
                                                },
                                            ),
                                    ),
                            ),
                    )
                    // Where it will run, in the tray's own margin: what the prompt
                    // is about rather than part of it.
                    .child(
                        h_flex()
                            .w_full()
                            .pt(px(chrome::TRAY_INSET))
                            .pr(px(2.))
                            .gap_2()
                            .flex_wrap()
                            .items_center()
                            .child(self.context_bar(cx)),
                    ),
            )
    }

    /// Keep the popup a sibling of its button so selecting a row cannot
    /// bubble back to the trigger and reopen the menu.
    fn picker_host(
        &self,
        kind: Picker,
        trigger: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(("picker-host", kind as usize))
            .relative()
            .min_w_0()
            .on_hover(cx.listener(|this, over: &bool, _, _| this.picker_chip_hovered = *over))
            .child(trigger)
            .children(self.picker_flyout(kind, cx))
    }

    fn picker_flyout(&self, kind: Picker, cx: &mut Context<Self>) -> Option<Div> {
        if self.picker != Some(kind) {
            return None;
        }
        let panel = self.picker_panel(cx)?;
        let card = div()
            .occlude()
            .child(panel)
            .on_mouse_down_out(cx.listener(move |this, _, _, cx| {
                if this.picker == Some(kind) && !this.picker_chip_hovered {
                    this.picker = None;
                    cx.notify();
                }
            }))
            .into_any_element();
        Some(match kind {
            Picker::Account | Picker::Agent | Picker::ServiceTier | Picker::Branch => {
                row_flyout(card)
            }
            _ => chip_flyout(card),
        })
    }

    /// The list the composer is offering, above the card.
    ///
    /// A panel rather than a menu: an agent's row has to say *why* it cannot be
    /// used, and "Claude Code — not signed in" is not a menu label. Choosing is
    /// still allowed — the user may be signing in in another window, and a
    /// picker that refuses the pick is not a picker.
    fn picker_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.picker?;
        // These float from their own chips instead; see `model_chip_button`
        // and `access_chip_button`.
        if matches!(
            picker,
            Picker::Model | Picker::ReasoningEffort | Picker::Access
        ) {
            return None;
        }
        if picker == Picker::Branch {
            return self.branch_picker_panel(cx);
        }
        let tokens = Tokens::global(cx);

        let rows: Vec<AnyElement> = match picker {
            // Every project, then the two things that are not one: registering
            // another, and deciding to work without any. Both belong here
            // rather than only in the sidebar — this is where the reader is
            // when they notice the chat is aimed at the wrong place.
            Picker::Project => {
                let mut rows: Vec<AnyElement> = self
                    .projects
                    .iter()
                    .map(|project| {
                        let name = project.name.clone();
                        let chosen = self.target_project.as_ref() == Some(&project.name);
                        self.picker_row(
                            SharedString::from(format!("project-option:{}", project.name.0)),
                            project.label.to_string(),
                            Some(project.path.to_string()),
                            chosen,
                            cx.listener(move |this, _, window, cx| {
                                this.choose_project(Some(name.clone()), window, cx)
                            }),
                            cx,
                        )
                    })
                    .collect();
                rows.push(self.picker_row(
                    SharedString::from("project-option:new"),
                    rust_i18n::t!("composer.project.new").to_string(),
                    None,
                    false,
                    cx.listener(|this, _, window, cx| {
                        this.picker = None;
                        this.open_add_project(window, cx);
                    }),
                    cx,
                ));
                rows.push(self.picker_row(
                    SharedString::from("project-option:none"),
                    rust_i18n::t!("composer.project.none").to_string(),
                    Some(rust_i18n::t!("composer.project.none.note").to_string()),
                    self.target_project.is_none(),
                    cx.listener(|this, _, window, cx| this.choose_project(None, window, cx)),
                    cx,
                ));
                rows
            }
            Picker::Conversation => self
                .workspace_sessions
                .iter()
                .map(|session| {
                    let id = session.id.clone();
                    self.picker_row(
                        SharedString::from(format!("conversation:{}", id.0)),
                        session.title.clone().unwrap_or_else(|| id.0.clone()),
                        session
                            .side_of
                            .as_ref()
                            .map(|side| side_chat::kind_label(side.kind)),
                        self.session.as_ref().and_then(|row| row.session.as_ref()) == Some(&id),
                        cx.listener(move |this, _, window, cx| {
                            this.choose_conversation(&id, window, cx)
                        }),
                        cx,
                    )
                })
                .collect(),
            Picker::Agent => self.agent_rows(cx),
            Picker::FanOut => return self.fan_out_panel(cx),
            Picker::Branch => unreachable!("the searchable branch panel returns above"),
            // The provider's logins, each with its headroom or its state:
            // the numbers beside the choice are what make a router
            // unnecessary (`docs/accounts.md` §7).
            Picker::Account => self.account_rows(cx),
            Picker::Access => unreachable!("the access card floats from its chip"),
            Picker::Command => self
                .commands
                .iter()
                .enumerate()
                .map(|(at, command)| {
                    let name = command.name.clone();
                    let description = match command.name.as_str() {
                        "goal" if command.scope == ginka_protocol::model::CommandScope::BuiltIn => {
                            rust_i18n::t!("composer.command.goal.description").to_string()
                        }
                        "side" if command.scope == ginka_protocol::model::CommandScope::BuiltIn => {
                            rust_i18n::t!("composer.command.side.description").to_string()
                        }
                        "btw" if command.scope == ginka_protocol::model::CommandScope::BuiltIn => {
                            rust_i18n::t!("composer.command.btw.description").to_string()
                        }
                        "plan" if command.scope == ginka_protocol::model::CommandScope::BuiltIn => {
                            rust_i18n::t!("composer.command.plan.description").to_string()
                        }
                        "fork" if command.scope == ginka_protocol::model::CommandScope::BuiltIn => {
                            rust_i18n::t!("composer.command.fork.description").to_string()
                        }
                        "clear"
                            if command.scope == ginka_protocol::model::CommandScope::BuiltIn =>
                        {
                            rust_i18n::t!("composer.command.clear.description").to_string()
                        }
                        _ => command.description.clone(),
                    };
                    self.picker_row(
                        SharedString::from(format!("command:{}", command.name)),
                        format!("/{}", command.name),
                        Some(match &command.argument_hint {
                            Some(hint) => format!("{hint} · {description}"),
                            None => description,
                        }),
                        at == self.picker_at,
                        cx.listener(move |this, _, window, cx| {
                            this.choose_command(&name.clone(), window, cx)
                        }),
                        cx,
                    )
                })
                .collect(),
            Picker::Skill => self
                .skills
                .iter()
                .enumerate()
                .map(|(at, skill)| {
                    let name = skill.name.clone();
                    self.picker_row(
                        SharedString::from(format!("skill:{}", skill.name)),
                        format!("${}", skill.name),
                        skill.description.clone(),
                        at == self.picker_at,
                        cx.listener(move |this, _, window, cx| {
                            this.choose_skill(&name.clone(), window, cx)
                        }),
                        cx,
                    )
                })
                .collect(),
            Picker::PullRequest => self
                .named_pull_requests
                .iter()
                .enumerate()
                .map(|(at, named)| {
                    let reference = named.reference.clone();
                    let (key, branch) = named.note();
                    self.picker_row(
                        SharedString::from(format!("pull-request:{reference}")),
                        named.label(),
                        Some(rust_i18n::t!(key, branch = branch).to_string()),
                        at == self.picker_at,
                        cx.listener(move |this, _, window, cx| {
                            this.choose_pull_request(&reference, window, cx)
                        }),
                        cx,
                    )
                })
                .collect(),
            Picker::Mention => self
                .mentions
                .iter()
                .enumerate()
                .map(|(at, mention)| {
                    let path = mention.text();
                    self.picker_row(
                        SharedString::from(format!("mention:{path}")),
                        mention.name(),
                        // Quietly, because two files with the same name are
                        // told apart by where they are.
                        match mention {
                            ginka_ui::mentions::Mention::Conversation { workspace, .. } => Some(
                                rust_i18n::t!("mention.conversation", workspace = workspace)
                                    .to_string(),
                            ),
                            ginka_ui::mentions::Mention::Model { agent_name, .. } => {
                                Some(rust_i18n::t!("mention.model", agent = agent_name).to_string())
                            }
                            file => file.place(),
                        },
                        at == self.picker_at,
                        cx.listener(move |this, _, window, cx| {
                            this.choose_mention(&path.clone(), window, cx)
                        }),
                        cx,
                    )
                })
                .collect(),
            Picker::Model => unreachable!("the searchable model panel returns above"),
            Picker::ReasoningEffort => unreachable!("floats from the model chip"),
            Picker::ServiceTier => {
                let mut rows = vec![self.picker_row(
                    "tier-option:default",
                    rust_i18n::t!("composer.option.provider_default").to_string(),
                    None,
                    self.model_options_to_start().1.is_none(),
                    cx.listener(|this, _, _, cx| {
                        let effort = this.model_options_to_start().0;
                        if !this.starting_new_session() {
                            this.update_existing_session_options(
                                this.model_to_start(),
                                effort,
                                None,
                                cx,
                            );
                            this.picker = None;
                            cx.notify();
                            return;
                        }
                        this.chosen_reasoning_effort = effort;
                        this.chosen_service_tier = None;
                        this.remember_current_model_options();
                        this.picker = None;
                        cx.notify();
                    }),
                    cx,
                )];
                if let Some(model) = self.selected_model() {
                    rows.extend(model.service_tiers.into_iter().map(|option| {
                        let picked = option.id.clone();
                        let chosen =
                            self.model_options_to_start().1.as_deref() == Some(option.id.as_str());
                        self.picker_row(
                            SharedString::from(format!("tier-option:{}", option.id)),
                            option.label,
                            None,
                            chosen,
                            cx.listener(move |this, _, _, cx| {
                                let effort = this.model_options_to_start().0;
                                if !this.starting_new_session() {
                                    this.update_existing_session_options(
                                        this.model_to_start(),
                                        effort,
                                        Some(picked.clone()),
                                        cx,
                                    );
                                    this.picker = None;
                                    cx.notify();
                                    return;
                                }
                                this.chosen_reasoning_effort = effort;
                                this.chosen_service_tier = Some(picked.clone());
                                this.remember_current_model_options();
                                this.picker = None;
                                cx.notify();
                            }),
                            cx,
                        )
                    }));
                }
                rows
            }
        };

        if rows.is_empty() {
            return None;
        }

        Some(
            v_flex()
                .w(px(match picker {
                    Picker::ServiceTier => 224.,
                    Picker::Agent | Picker::Conversation => 310.,
                    Picker::Project | Picker::Account => 400.,
                    _ => 440.,
                }))
                .p_1()
                .gap_0p5()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().menu_gradient())
                .shadow(tokens.colors().float_shadow())
                .border_1()
                .border_color(tokens.colors().border_strong)
                .id(("composer-picker", picker as usize))
                .max_h(px(320.))
                .overflow_y_scroll()
                .when(
                    matches!(
                        picker,
                        Picker::Command | Picker::Mention | Picker::Skill | Picker::PullRequest
                    ),
                    |list| list.track_scroll(&self.picker_scroll),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// Searchable model catalogue, grouped by the CLI that advertised it.
    ///
    /// Providers are switchable only before a conversation starts. Once a
    /// vendor session exists, changing its model remains possible when that
    /// driver supports it, but moving the conversation is the explicit
    /// handoff flow rather than a surprising side effect of this popover.
    fn model_picker_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tokens = Tokens::global(cx).clone();
        let (providers, tab) = self.model_picker_scope()?;
        let choices = ginka_ui::models::choices(&providers, &tab, &self.model_filter);
        let searching = !self.model_filter.trim().is_empty();
        let has_favorites = providers
            .iter()
            .any(|provider| provider.models.iter().any(|model| model.favorite));
        let on_favorites = tab == ginka_ui::models::Tab::Favorites;
        // An existing conversation keeps its agent, so its favorites are
        // already at the top of the one list there is.
        let favorites_tab = (has_favorites && self.starting_new_session()).then(|| {
            div()
                .id("model-provider:favorites")
                .size(px(32.))
                .rounded(px(tokens.radius.mark))
                .flex()
                .items_center()
                .justify_center()
                .when(on_favorites, |this| this.bg(tokens.colors().row_active()))
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .tooltip(|window, cx| {
                    Tooltip::new(rust_i18n::t!("composer.model.favorites").to_string())
                        .build(window, cx)
                })
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.show_model_tab(None, window, cx);
                }))
                .child(
                    Icon::new(IconName::Star)
                        .size_4()
                        .text_color(if on_favorites {
                            tokens.colors().text_primary
                        } else {
                            tokens.colors().text_muted
                        }),
                )
        });
        let active_id = match &tab {
            ginka_ui::models::Tab::Agent(id) => Some(id.clone()),
            ginka_ui::models::Tab::Favorites => None,
        };
        let active = providers
            .iter()
            .find(|provider| Some(&provider.id) == active_id.as_ref());
        let signed_out_agent = active
            .filter(|agent| ginka_ui::models::signed_out(agent))
            .map(|agent| (agent.display_name.clone(), agent.program.clone()));
        let names: std::collections::HashMap<String, String> = providers
            .iter()
            .map(|provider| (provider.id.clone(), provider.display_name.clone()))
            .collect();

        let provider_tabs: Vec<_> = providers
            .into_iter()
            .map(|provider| {
                let id = provider.id.clone();
                let signed_out = ginka_ui::models::signed_out(&provider);
                let label = if signed_out {
                    format!(
                        "{} — {}",
                        provider.display_name,
                        rust_i18n::t!("composer.agent.signed_out")
                    )
                } else {
                    provider.display_name.clone()
                };
                let selected = Some(&id) == active_id.as_ref();
                let agent = ginka_ui::workspace::Agent::from_id(&provider.id);
                div()
                    .id(SharedString::from(format!("model-provider:{id}")))
                    .size(px(32.))
                    .flex_none()
                    .rounded(px(tokens.radius.mark))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(selected, |this| this.bg(tokens.colors().row_active()))
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_model_tab(Some(id.clone()), window, cx);
                    }))
                    .child({
                        // The vendor's mark in its own colour; the rail is where
                        // a reader picks a vendor, and a mark is read at a glance.
                        // Unchosen marks recede, and a signed-out one further.
                        let color = agent
                            .brand_color()
                            .unwrap_or(tokens.colors().text_primary)
                            .opacity(match (selected, signed_out) {
                                (_, true) => 0.35,
                                (true, false) => 1.0,
                                (false, false) => 0.6,
                            });
                        match agent {
                            // Several of these would all have the same mark.
                            ginka_ui::workspace::Agent::Other(_) => div()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(color)
                                .child(
                                    provider
                                        .display_name
                                        .chars()
                                        .take(1)
                                        .flat_map(char::to_uppercase)
                                        .collect::<String>(),
                                )
                                .into_any_element(),
                            _ => agent.logo().size_4().text_color(color).into_any_element(),
                        }
                    })
            })
            .collect();

        // Said above the list rather than by hiding the provider: its models
        // are still the ones it will run once signed in.
        let signed_out_notice = signed_out_agent.map(|(agent, program)| {
            h_flex()
                .mx_1()
                .mt_1()
                .px(px(10.))
                .py(px(8.))
                .gap(px(8.))
                .items_start()
                .rounded(px(tokens.radius.control))
                .bg(tokens.colors().row_hover())
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3p5()
                        .mt(px(1.))
                        .text_color(tokens.colors().text_secondary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(tokens.colors().text_secondary)
                        .child(
                            rust_i18n::t!(
                                "composer.model.signed_out",
                                agent = agent,
                                program = program
                            )
                            .to_string(),
                        ),
                )
        });

        let current = self.model_to_start();
        let current_agent = self.agent_to_start();
        let mut rows: Vec<AnyElement> = choices
            .into_iter()
            .enumerate()
            .map(|(at, choice)| {
                let highlighted = at == self.picker_at;
                let ours = current_agent.as_deref() == Some(choice.agent.as_str());
                let agent_name = names.get(&choice.agent).cloned().unwrap_or_default();
                let taken = choice.clone();
                let take = cx.listener(move |this, _: &gpui::ClickEvent, window, cx| {
                    this.take_model(taken.clone(), window, cx);
                });
                match choice.pick {
                    Pick::Default => self.model_row(
                        "model-option:default",
                        rust_i18n::t!("composer.option.provider_default").to_string(),
                        Some(agent_name),
                        ours && current.is_none(),
                        highlighted,
                        None,
                        take,
                        cx,
                    ),
                    Pick::Add(id) => self.model_row(
                        "model-option:add",
                        rust_i18n::t!("composer.model.add", model = id).to_string(),
                        Some(rust_i18n::t!("composer.model.add.note").to_string()),
                        false,
                        highlighted,
                        None,
                        take,
                        cx,
                    ),
                    Pick::Model(model) => {
                        let note = if searching || on_favorites {
                            Some(agent_name)
                        } else if model.added {
                            Some(rust_i18n::t!("composer.model.added").to_string())
                        } else {
                            None
                        };
                        let star = self.favorite_button(&choice.agent, &model, cx);
                        self.model_row(
                            SharedString::from(format!(
                                "model-option:{}:{}",
                                choice.agent, model.id
                            )),
                            model.label,
                            note,
                            ours && current.as_deref() == Some(model.id.as_str()),
                            highlighted,
                            Some(star),
                            take,
                            cx,
                        )
                    }
                }
            })
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .px_3()
                    .py_4()
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("composer.model.empty").to_string())
                    .into_any_element(),
            );
        }

        Some(
            h_flex()
                .w(px(356.))
                // One height for every provider and every search: the card
                // grows upward, so a shorter list would move the rail from
                // under the pointer that is choosing on it.
                .h(px(320.))
                .items_stretch()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().menu_gradient())
                .border_1()
                .border_color(tokens.colors().border_strong)
                .shadow(tokens.colors().float_shadow())
                .overflow_hidden()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    // The chip toggles itself; anywhere else puts it away.
                    if !this.picker_chip_hovered {
                        this.picker = None;
                        cx.notify();
                    }
                }))
                .child(
                    v_flex()
                        .id("model-providers")
                        .w(px(48.))
                        .h_full()
                        .overflow_y_scroll()
                        .p_2()
                        .gap_1()
                        .items_center()
                        .border_r_1()
                        .border_color(tokens.colors().border_subtle)
                        .children(favorites_tab)
                        .children(provider_tabs),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(
                            h_flex()
                                .h(px(40.))
                                .flex_shrink_0()
                                .px_3()
                                .gap_2()
                                .items_center()
                                .border_b_1()
                                .border_color(tokens.colors().border_subtle)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size_3p5()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.model_query)
                                            .appearance(false)
                                            .focus_bordered(false),
                                    ),
                                ),
                        )
                        .children(signed_out_notice)
                        .child(
                            v_flex()
                                .id("model-options")
                                .flex_1()
                                .min_h_0()
                                .p_1()
                                .gap_0p5()
                                .overflow_y_scroll()
                                .track_scroll(&self.picker_scroll)
                                .children(rows),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The agents whose models can be chosen now, and the list on screen.
    fn model_picker_scope(&self) -> Option<(Vec<AgentStatus>, ginka_ui::models::Tab)> {
        use ginka_ui::models::Tab;
        let mut providers: Vec<AgentStatus> = ginka_ui::models::available_providers(&self.agents)
            .into_iter()
            .cloned()
            .collect();
        if !self.starting_new_session() {
            let current = self.agent_to_start()?;
            providers.retain(|provider| provider.id == current);
        } else if self.model_favorites {
            return Some((providers, Tab::Favorites));
        }
        let active = self
            .agent_to_start()
            .filter(|id| providers.iter().any(|provider| provider.id == *id))
            .or_else(|| providers.first().map(|provider| provider.id.clone()))?;
        Some((providers, Tab::Agent(active)))
    }

    /// The rows of the model picker as it stands.
    fn model_choices(&self) -> Vec<ginka_ui::models::Choice> {
        self.model_picker_scope()
            .map(|(providers, tab)| ginka_ui::models::choices(&providers, &tab, &self.model_filter))
            .unwrap_or_default()
    }

    /// Open the model picker: on the favorites when the next conversation can
    /// take any of them, with the model in use highlighted.
    fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = Some(Picker::Model);
        self.model_favorites = self.starting_new_session()
            && ginka_ui::models::available_providers(&self.agents)
                .iter()
                .any(|agent| agent.models.iter().any(|model| model.favorite));
        self.model_filter.clear();
        self.model_query
            .update(cx, |query, cx| query.set_value("", window, cx));
        self.model_query.read(cx).focus_handle(cx).focus(window, cx);
        self.highlight_current_model();
        cx.notify();
    }

    /// Start the highlight of the model list on the model in use.
    fn highlight_current_model(&mut self) {
        let (agent, model) = (self.agent_to_start(), self.model_to_start());
        let at = self.model_choices().iter().position(|choice| {
            Some(&choice.agent) == agent.as_ref()
                && match &choice.pick {
                    Pick::Model(listed) => Some(&listed.id) == model.as_ref(),
                    Pick::Default => model.is_none(),
                    Pick::Add(_) => false,
                }
        });
        self.highlight(at.unwrap_or_default());
    }

    /// Show one agent's models, which makes it the one to start, or the
    /// favorites.
    fn show_model_tab(
        &mut self,
        agent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model_favorites = agent.is_none();
        if let Some(agent) = agent {
            self.choose_agent(agent);
        }
        self.model_filter.clear();
        self.model_query
            .update(cx, |query, cx| query.set_value("", window, cx));
        self.highlight_current_model();
        cx.notify();
    }

    /// Start the next conversation with `agent`. The model and the login
    /// belonged to the one before; they mean nothing to the new one.
    fn choose_agent(&mut self, agent: String) {
        self.chosen_agent = Some(agent);
        self.chosen_model = None;
        self.chosen_reasoning_effort = None;
        self.chosen_service_tier = None;
        self.chosen_account = None;
    }

    /// Do what a row of the model picker stands for.
    fn take_model(
        &mut self,
        choice: ginka_ui::models::Choice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What comes next is the prompt.
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
        if let Pick::Add(id) = choice.pick {
            return self.add_model(choice.agent, id, cx);
        }
        if self.starting_new_session() && self.agent_to_start().as_ref() != Some(&choice.agent) {
            self.choose_agent(choice.agent);
        }
        let model = match choice.pick {
            Pick::Model(model) => Some(model.id),
            _ => None,
        };
        self.choose_model(model, cx);
    }

    /// The star that marks a model to be found first.
    fn favorite_button(
        &self,
        agent: &str,
        model: &ProviderModel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let favorite = model.favorite;
        let (agent, id) = (agent.to_string(), model.id.clone());
        let tip = if favorite {
            rust_i18n::t!("composer.model.unfavorite")
        } else {
            rust_i18n::t!("composer.model.favorite")
        };
        div()
            .id(SharedString::from(format!("model-favorite:{agent}:{id}")))
            .p(px(3.))
            .rounded(px(tokens.radius.control))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .tooltip(move |window, cx| Tooltip::new(tip.to_string()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| {
                // The row under it would choose the model.
                cx.stop_propagation();
                this.set_favorite_model(agent.clone(), id.clone(), !favorite, cx);
            }))
            .child(
                Icon::new(if favorite {
                    IconName::StarFill
                } else {
                    IconName::Star
                })
                .size_3p5()
                .text_color(if favorite {
                    tokens.colors().text_secondary
                } else {
                    tokens.colors().text_muted.opacity(0.6)
                }),
            )
            .into_any_element()
    }

    /// Mark a model, or take the mark away.
    fn set_favorite_model(
        &mut self,
        agent: String,
        model: String,
        favorite: bool,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (set, agents) = cx
                .background_spawn(async move {
                    let set = link.set_favorite_model(agent, model, favorite).await;
                    (set, link.agents().await)
                })
                .await;
            this.update(cx, |this, cx| {
                match set {
                    Ok(()) => this.agents = agents,
                    Err(error) => this.show_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// One model in the picker: its name, what it can be tuned by, and a
    /// check on the one the next turn will use.
    #[allow(clippy::too_many_arguments)]
    fn model_row(
        &self,
        id: impl Into<ElementId>,
        label: String,
        note: Option<String>,
        chosen: bool,
        highlighted: bool,
        star: Option<AnyElement>,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let tokens = Tokens::global(cx);
        h_flex()
            .id(id)
            .w_full()
            .h(px(32.))
            // A long list scrolls; its rows keep their height.
            .flex_shrink_0()
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(tokens.colors().row_hover()))
            .hover(|this| this.bg(tokens.colors().row_active()))
            .on_click(on_click)
            .child(
                div()
                    .min_w_0()
                    .text_size(px(13.))
                    .text_color(tokens.colors().text_primary)
                    .truncate()
                    .child(label),
            )
            // The name is what is being chosen, so a long note is cut before
            // it is: the note gives up its width many times faster.
            .child(
                h_flex()
                    .flex_grow(1.)
                    .flex_shrink(1000.)
                    .min_w_0()
                    .justify_end()
                    .children(note.map(|note| {
                        div()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(tokens.colors().text_muted)
                            .truncate()
                            .child(note)
                    })),
            )
            .children(chosen.then(|| {
                Icon::new(IconName::Check)
                    .size_3p5()
                    .text_color(tokens.colors().text_secondary)
            }))
            .children(star)
            .into_any_element()
    }

    /// Open the branch picker and read git's current branch ownership.
    fn open_branch_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker == Some(Picker::Branch) {
            self.picker = None;
            cx.notify();
            return;
        }
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        self.picker = Some(Picker::Branch);
        self.branch_filter.clear();
        self.branches.clear();
        self.branch_error = None;
        self.branch_busy = true;
        self.branch_query
            .update(cx, |query, cx| query.set_value("", window, cx));
        self.branch_query
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();

        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { link.branches(&workspace).await })
                .await;
            this.update(cx, |this, cx| {
                this.branch_busy = false;
                match result {
                    Ok(branches) => this.branches = branches,
                    Err(error) => this.branch_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Take Return in the branch search as create or the best selectable match.
    fn take_branch_choice(&mut self, cx: &mut Context<Self>) {
        let Some(submission) =
            ginka_ui::branches::branch_submission(&self.branches, &self.branch_filter)
        else {
            return;
        };
        match submission {
            ginka_ui::branches::BranchSubmission::KeepCurrent => {
                self.picker = None;
                cx.notify();
            }
            ginka_ui::branches::BranchSubmission::Switch(branch) => {
                self.choose_branch(branch, false, cx)
            }
            ginka_ui::branches::BranchSubmission::Create(branch) => {
                self.choose_branch(branch, true, cx)
            }
        }
    }

    /// Switch or create the branch named by the picker.
    fn choose_branch(&mut self, branch: String, create: bool, cx: &mut Context<Self>) {
        if self.branch_busy {
            return;
        }
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        self.branch_busy = true;
        self.branch_error = None;
        cx.notify();

        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(
                    async move { link.checkout_branch(&workspace, branch, create).await },
                )
                .await;
            this.update(cx, |this, cx| {
                this.branch_busy = false;
                match result {
                    Ok(()) => {
                        this.picker = None;
                        this.branch_filter.clear();
                    }
                    Err(error) => this.branch_error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Searchable local branches plus an inline create action.
    fn branch_picker_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tokens = Tokens::global(cx).clone();
        let options = ginka_ui::branches::matching_branches(&self.branches, &self.branch_filter);
        let create = ginka_ui::branches::new_branch_candidate(&self.branches, &self.branch_filter);
        let mut rows: Vec<AnyElement> = Vec::new();

        for option in options {
            let name = option.branch.name.clone();
            match option.availability {
                ginka_ui::branches::BranchAvailability::Current => {
                    rows.push(self.picker_row(
                        SharedString::from(format!("branch-option:{name}")),
                        name,
                        Some(rust_i18n::t!("composer.branch.current").to_string()),
                        true,
                        cx.listener(|this, _, _, cx| {
                            this.picker = None;
                            cx.notify();
                        }),
                        cx,
                    ));
                }
                ginka_ui::branches::BranchAvailability::Available => {
                    let picked = name.clone();
                    rows.push(self.picker_row(
                        SharedString::from(format!("branch-option:{name}")),
                        name,
                        None,
                        false,
                        cx.listener(move |this, _, _, cx| {
                            this.choose_branch(picked.clone(), false, cx)
                        }),
                        cx,
                    ));
                }
                ginka_ui::branches::BranchAvailability::CheckedOutAt(path) => {
                    rows.push(
                        h_flex()
                            .id(SharedString::from(format!("branch-option:{name}")))
                            .w_full()
                            .h(px(30.))
                            .px(px(9.))
                            .gap(px(8.))
                            .items_center()
                            .rounded(px(tokens.radius.control))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(13.))
                                    .text_color(tokens.colors().text_muted)
                                    .truncate()
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(tokens.colors().text_muted)
                                    .truncate()
                                    .child(
                                        rust_i18n::t!(
                                            "composer.branch.checked_out",
                                            path = path.display().to_string()
                                        )
                                        .to_string(),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
            }
        }

        if let Some(branch) = create {
            let picked = branch.clone();
            rows.push(self.picker_row(
                SharedString::from("branch-option:create"),
                rust_i18n::t!("composer.branch.create", branch = branch).to_string(),
                None,
                false,
                cx.listener(move |this, _, _, cx| this.choose_branch(picked.clone(), true, cx)),
                cx,
            ));
        }

        if rows.is_empty() && self.branch_busy {
            rows.push(
                div()
                    .px_3()
                    .py_4()
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("composer.branch.loading").to_string())
                    .into_any_element(),
            );
        } else if rows.is_empty() && self.branch_error.is_none() {
            rows.push(
                div()
                    .px_3()
                    .py_4()
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("composer.branch.empty").to_string())
                    .into_any_element(),
            );
        }

        Some(
            v_flex()
                .w(px(380.))
                .max_h(px(320.))
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().menu_gradient())
                .border_1()
                .border_color(tokens.colors().border_strong)
                .shadow(tokens.colors().float_shadow())
                .overflow_hidden()
                .child(
                    div()
                        .p_2()
                        .border_b_1()
                        .border_color(tokens.colors().border_subtle)
                        .child(ginka_ui::field::input(&self.branch_query)),
                )
                .children(self.branch_error.clone().map(|error| {
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(12.))
                        .text_color(tokens.colors().status_error)
                        .child(error)
                }))
                .child(
                    v_flex()
                        .p_1()
                        .gap_0p5()
                        .overflow_y_scrollbar()
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    /// Add a model the agent does not list, and choose it.
    fn add_model(&mut self, agent: String, model: String, cx: &mut Context<Self>) {
        self.picker = None;
        cx.notify();
        self.set_added_model(agent, model, true, cx);
    }

    /// Add or forget a model of the reader's own; one added is chosen.
    fn set_added_model(
        &mut self,
        agent: String,
        model: String,
        added: bool,
        cx: &mut Context<Self>,
    ) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (id, name) = (agent.clone(), model.clone());
            let (set, agents) = cx
                .background_spawn(async move {
                    let set = link.set_added_model(id, name, added).await;
                    (set, link.agents().await)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Err(error) = set {
                    this.show_notice(error, cx);
                    return;
                }
                this.agents = agents;
                if added {
                    if this.starting_new_session() {
                        this.chosen_agent = Some(agent.clone());
                        this.chosen_account = None;
                    }
                    // Not if the reader went on to another agent meanwhile.
                    if this.agent_to_start().as_ref() == Some(&agent) {
                        this.choose_model(Some(model), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Apply a model choice and preserve the most recent valid effort/tier.
    fn choose_model(&mut self, picked: Option<String>, cx: &mut Context<Self>) {
        if !self.starting_new_session() {
            let recent = picked
                .as_ref()
                .and_then(|picked| self.models().into_iter().find(|model| model.id == *picked))
                .and_then(|model| {
                    self.agent_to_start()
                        .map(|agent| self.settings.recent_model_options(&agent, &model))
                })
                .unwrap_or_default();
            self.update_existing_session_options(
                picked,
                recent.reasoning_effort,
                recent.service_tier,
                cx,
            );
        } else {
            self.chosen_model = picked.clone();
            self.chosen_reasoning_effort = None;
            self.chosen_service_tier = None;
            if let Some(agent) = self.agent_to_start() {
                if let Some(picked) = picked {
                    self.settings.remember_model(agent.clone(), picked);
                    if let Some(model) = self.selected_model() {
                        let recent = self.settings.recent_model_options(&agent, &model);
                        self.chosen_reasoning_effort = recent.reasoning_effort;
                        self.chosen_service_tier = recent.service_tier;
                    }
                } else {
                    self.settings.forget_model(&agent);
                }
                self.persist();
            }
        }
        self.picker = None;
        cx.notify();
    }

    /// One option in an open picker.
    fn picker_row(
        &self,
        id: impl Into<ElementId>,
        label: String,
        note: Option<String>,
        chosen: bool,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let tokens = Tokens::global(cx);
        h_flex()
            .id(id)
            .w_full()
            .flex_shrink_0()
            .role(gpui::Role::Button)
            .aria_label(label.clone())
            .focusable()
            .tab_stop(true)
            .focus_visible(|style| style.bg(tokens.colors().row_active()))
            .h(px(32.))
            .px(px(9.))
            .gap(px(8.))
            .items_center()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .when(chosen, |this| this.bg(tokens.colors().row_active()))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .on_click(on_click)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(13.))
                    .text_color(tokens.colors().text_primary)
                    .truncate()
                    .child(label),
            )
            .children(note.map(|note| {
                div()
                    .min_w_0()
                    .max_w(relative(0.55))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(tokens.colors().text_muted)
                    .child(note)
            }))
            .children(chosen.then(|| {
                Icon::new(IconName::Check)
                    .size_3p5()
                    .flex_shrink_0()
                    .text_color(tokens.colors().accent)
            }))
            .into_any_element()
    }

    /// The models the chosen agent offers, if it offers a choice.
    fn models(&self) -> Vec<ProviderModel> {
        self.agent_to_start()
            .and_then(|id| {
                self.agents
                    .iter()
                    .find(|agent| agent.id == id)
                    .map(|agent| agent.models.clone())
            })
            .unwrap_or_default()
    }

    /// The explicit model, then the last valid choice for this provider.
    fn model_to_start(&self) -> Option<String> {
        if !self.starting_new_session() {
            return self.session.as_ref().and_then(|row| row.model.clone());
        }
        if let Some(model) = &self.chosen_model {
            return Some(model.clone());
        }
        let agent = self.agent_to_start()?;
        let models = self.models();
        self.settings
            .recent_model(&agent, &models)
            .map(str::to_string)
    }

    /// The catalogue entry for the model that will run next.
    fn selected_model(&self) -> Option<ProviderModel> {
        let chosen = self.model_to_start()?;
        self.models().into_iter().find(|model| model.id == chosen)
    }

    /// Valid effort and tier choices for the next turn.
    fn model_options_to_start(&self) -> (Option<String>, Option<String>) {
        let Some(model) = self.selected_model() else {
            return (None, None);
        };
        if !self.starting_new_session() {
            let Some(row) = self.session.as_ref() else {
                return (None, None);
            };
            return (
                row.reasoning_effort
                    .as_ref()
                    .filter(|effort| model.supports_reasoning_effort(effort))
                    .cloned(),
                row.service_tier
                    .as_ref()
                    .filter(|tier| model.supports_service_tier(tier))
                    .cloned(),
            );
        }
        let Some(agent) = self.agent_to_start() else {
            return (None, None);
        };
        let recent = self.settings.recent_model_options(&agent, &model);
        let effort = self
            .chosen_reasoning_effort
            .as_ref()
            .filter(|effort| model.supports_reasoning_effort(effort))
            .cloned()
            .or(recent.reasoning_effort);
        let tier = self
            .chosen_service_tier
            .as_ref()
            .filter(|tier| model.supports_service_tier(tier))
            .cloned()
            .or(recent.service_tier);
        (effort, tier)
    }

    /// Persist the currently selected non-default options for this model.
    fn remember_current_model_options(&mut self) {
        let Some(agent) = self.agent_to_start() else {
            return;
        };
        let Some(model) = self.selected_model() else {
            return;
        };
        self.settings.remember_model_options(
            &agent,
            &model.id,
            self.chosen_reasoning_effort.clone(),
            self.chosen_service_tier.clone(),
        );
        self.persist();
    }

    /// Apply a complete provider option set to the selected conversation.
    fn update_existing_session_options(
        &mut self,
        model: Option<String>,
        reasoning_effort: Option<String>,
        service_tier: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.session.as_mut() else {
            return;
        };
        let Some(session) = row.session.clone() else {
            return;
        };
        let previous = (
            row.model.clone(),
            row.reasoning_effort.clone(),
            row.service_tier.clone(),
        );
        let requested = (model, reasoning_effort, service_tier);
        row.model = requested.0.clone();
        row.reasoning_effort = requested.1.clone();
        row.service_tier = requested.2.clone();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let sending = requested.clone();
            let original_session = session.clone();
            let result = cx
                .background_spawn(async move {
                    link.update_session_options(session, sending.0, sending.1, sending.2)
                        .await
                })
                .await;
            this.update(cx, |this, cx| {
                let mut accepted = None;
                if let Some(row) = this.session.as_mut() {
                    if row.session.as_ref() != Some(&original_session) {
                        return;
                    }
                    let current = (
                        row.model.clone(),
                        row.reasoning_effort.clone(),
                        row.service_tier.clone(),
                    );
                    // A newer click already won. Its response will settle its
                    // own optimistic state; this older one must not overwrite
                    // or roll it back when requests finish out of order.
                    if current != requested {
                        return;
                    }
                    match &result {
                        Some((session, _)) => {
                            row.session = Some(session.id.clone());
                            row.model = session.model.clone();
                            row.reasoning_effort = session.reasoning_effort.clone();
                            row.service_tier = session.service_tier.clone();
                            accepted = Some((
                                session.agent.clone(),
                                session.model.clone(),
                                session.reasoning_effort.clone(),
                                session.service_tier.clone(),
                            ));
                        }
                        _ => {
                            row.model = previous.0.clone();
                            row.reasoning_effort = previous.1.clone();
                            row.service_tier = previous.2.clone();
                        }
                    }
                }
                if let Some((agent, model, effort, tier)) = accepted {
                    this.change_settings(
                        move |settings| match &model {
                            Some(model) => {
                                settings.remember_model(&agent, model);
                                settings.remember_model_options(
                                    &agent,
                                    model,
                                    effort.clone(),
                                    tier.clone(),
                                );
                            }
                            None => settings.forget_model(&agent),
                        },
                        cx,
                    );
                    this.persist();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Put back what was being typed here when it was last left.
    fn load_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let text = cx
                .background_spawn(async move { link.draft(&workspace).await })
                .await;
            if text.is_empty() {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                // Only into an empty composer: a draft arriving late must not
                // overwrite something the user has already started typing.
                if this.composer.read(cx).value().is_empty() {
                    this.composer
                        .update(cx, |state, cx| state.set_value(text, window, cx));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Keep what is being typed in the workspace on screen.
    ///
    /// Written through the daemon rather than held here: a second window on
    /// the same workspace is looking at the same draft.
    fn save_composer_draft(&self, text: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            return;
        };
        if self.editing_queued_message.is_some() {
            return;
        }
        let link = self.link.clone();
        cx.background_spawn(async move { link.save_draft(&workspace, text).await })
            .detach();
    }

    /// Offer the skills the `$` being typed may mean. Answers whether one is
    /// being typed.
    fn offer_skills(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(query) = ginka_ui::transcript::skill_being_typed(text) else {
            if self.picker == Some(Picker::Skill) {
                self.picker = None;
                self.skills.clear();
            }
            return false;
        };
        let query = query.to_string();
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        let project = self.target_project.clone();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = query.clone();
            let found = cx
                .background_spawn(
                    async move { link.callable_skills(workspace, project, &asked).await },
                )
                .await;
            this.update(cx, |this, cx| {
                let text = this.composer.read(cx).value();
                // The answer to an earlier keystroke, or to a finished word.
                if ginka_ui::transcript::skill_being_typed(&text) != Some(query.as_str()) {
                    return;
                }
                this.skills = found;
                this.highlight(0);
                this.picker = (!this.skills.is_empty()).then_some(Picker::Skill);
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    /// Offer the pull requests the `#` being typed may mean, in every
    /// repository of the workspace or in the project chosen for the next chat.
    /// Answers whether one is being typed.
    fn offer_pull_requests(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        /// Long enough that a word typed at once is asked about once.
        const PAUSE: std::time::Duration = std::time::Duration::from_millis(150);
        let Some(query) = ginka_ui::transcript::pull_request_being_typed(text) else {
            if self.picker == Some(Picker::PullRequest) {
                self.picker = None;
                self.named_pull_requests.clear();
            }
            return false;
        };
        let query = query.to_string();
        if self.picker == Some(Picker::PullRequest) {
            let shown = std::mem::take(&mut self.named_pull_requests);
            self.named_pull_requests = ginka_ui::pull_request_mentions::narrowed(shown, &query);
            self.highlight(0);
            if self.named_pull_requests.is_empty() {
                self.picker = None;
            }
        }
        let workspace = self.session.as_ref().map(|row| row.workspace.clone());
        let others: Vec<WorkspaceId> = self
            .session
            .iter()
            .flat_map(|row| &row.repositories)
            .map(|known| known.id.clone())
            .collect();
        let project = self.target_project.clone();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let still = |this: &Self, cx: &App| {
                let text = this.composer.read(cx).value();
                ginka_ui::transcript::pull_request_being_typed(&text) == Some(query.as_str())
            };
            cx.background_executor().timer(PAUSE).await;
            if !this.update(cx, |this, cx| still(this, cx)).unwrap_or(false) {
                return;
            }
            let asked = query.clone();
            let found = cx
                .background_spawn(async move {
                    let own = link.find_pull_requests(workspace, project, &asked).await;
                    let mut elsewhere = Vec::new();
                    for id in others {
                        elsewhere.push(link.find_pull_requests(Some(id), None, &asked).await);
                    }
                    ginka_ui::pull_request_mentions::listed(own, elsewhere)
                })
                .await;
            this.update(cx, |this, cx| {
                if !still(this, cx) {
                    return;
                }
                this.named_pull_requests = found;
                this.highlight(0);
                this.picker = (!this.named_pull_requests.is_empty()).then_some(Picker::PullRequest);
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    /// What the composer does on every keystroke.
    ///
    /// Two things, both of which have to be cheap: keep the draft, so leaving
    /// does not lose it, and offer files while a mention is being typed.
    fn composer_changed(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // Send is lit by what is in the draft, with a workspace or without.
        cx.notify();
        let text = self.composer.read(cx).value().to_string();
        if self.offer_skills(&text, cx) || self.offer_pull_requests(&text, cx) {
            return self.save_composer_draft(text, cx);
        }
        let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) else {
            // Nothing to look for files in yet, but other conversations can
            // be cited from the first message on.
            return self.offer_mentions(&text, None, cx);
        };
        self.save_composer_draft(text.clone(), cx);
        // A command takes the whole prompt, so it is asked about first.
        if let Some(query) = ginka_ui::transcript::command_being_typed(&text) {
            let query = query.to_string();
            let link = self.link.clone();
            let for_commands = workspace.clone();
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_spawn(async move { link.commands(&for_commands, &query).await })
                    .await;
                this.update(cx, |this, cx| {
                    let still =
                        ginka_ui::transcript::command_being_typed(&this.composer.read(cx).value())
                            .is_some();
                    this.commands = found;
                    this.highlight(0);
                    this.picker = (still && !this.commands.is_empty()).then_some(Picker::Command);
                    cx.notify();
                })
                .ok();
            })
            .detach();
            return;
        }
        if self.picker == Some(Picker::Command) {
            self.picker = None;
            self.commands.clear();
        }

        self.offer_mentions(&text, Some(workspace), cx);
    }

    /// Offer what the `@` being typed could name: the files of `workspace`,
    /// when there is one, and other conversations.
    fn offer_mentions(
        &mut self,
        text: &str,
        workspace: Option<WorkspaceId>,
        cx: &mut Context<Self>,
    ) {
        match ginka_ui::transcript::mention_being_typed(text) {
            Some(query) => {
                let query = query.to_string();
                let asked = query.clone();
                let link = self.link.clone();
                let (models, only_models) = ginka_ui::mentions::models_named(&self.agents, &query);
                let current = self.session.as_ref().and_then(|row| row.session.clone());
                let others: Vec<(WorkspaceId, String)> = self
                    .session
                    .iter()
                    .flat_map(|row| &row.repositories)
                    .map(|known| (known.id.clone(), known.name.clone()))
                    .collect();
                cx.spawn(async move |this, cx| {
                    let found = cx
                        .background_spawn(async move {
                            let mut found = Vec::new();
                            if let Some(workspace) = &workspace {
                                found.push((None, false, link.files(workspace, &query).await));
                            }
                            for (id, name) in others {
                                let (query, named) = ginka_ui::mentions::query_in(&query, &name);
                                let files = link.files(&id, query).await;
                                found.push((Some(name), named, files));
                            }
                            let (title, wanted) = ginka_ui::mentions::conversation_query(&query);
                            let offered = ginka_ui::mentions::with_conversations(
                                ginka_ui::mentions::ranked(found),
                                link.find_sessions(title).await,
                                wanted,
                                current.as_ref(),
                            );
                            ginka_ui::mentions::with_models(offered, models, only_models)
                        })
                        .await;
                    this.update(cx, |this, cx| {
                        // Only what was asked last: an answer may arrive after
                        // more was typed, or after the word was finished.
                        let text = this.composer.read(cx).value();
                        let typed = ginka_ui::transcript::mention_being_typed(&text);
                        if typed.is_some_and(|typed| typed != asked) {
                            return;
                        }
                        let still = typed.is_some();
                        this.mentions = found;
                        this.highlight(0);
                        this.picker = (still && !this.mentions.is_empty())
                            .then_some(Picker::Mention)
                            .or(match this.picker {
                                Some(Picker::Mention) => None,
                                other => other,
                            });
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            None => {
                if self.picker == Some(Picker::Mention) {
                    self.picker = None;
                    self.mentions.clear();
                    cx.notify();
                }
            }
        }
    }

    /// The conversation on screen.
    fn shown_session(&self) -> Option<&SessionId> {
        self.session.as_ref().and_then(|row| row.session.as_ref())
    }

    /// A conversation moved from `before` to `now`: forget what was suggested
    /// for where it stood, and ask again when it is the one on screen, its
    /// turn has ended and nothing is waiting to be sent or being written.
    fn ask_for_suggestion(
        &mut self,
        session: &SessionId,
        before: Option<SessionState>,
        now: SessionState,
        cx: &mut Context<Self>,
    ) {
        if self.suggested.as_ref().is_some_and(|(of, _)| of == session) {
            self.suggested = None;
        }
        if !ginka_ui::composer::turn_ended(before, now)
            || self.shown_session() != Some(session)
            || !self.queued_messages.is_empty()
            || !self.composer.read(cx).value().is_empty()
        {
            return;
        }
        let link = self.link.clone();
        let session = session.clone();
        cx.background_spawn(async move { link.suggest_prompt(session).await })
            .detach();
    }

    /// The suggestion the composer is showing, if it is.
    fn suggestion(&self, cx: &App) -> Option<&str> {
        let (session, text) = self.suggested.as_ref()?;
        let showing = self.shown_session() == Some(session)
            && self.session_state != Some(SessionState::AwaitingInput)
            && self.picker.is_none()
            && self.attachments.is_empty()
            && self.editing_prompt.is_none()
            && self.editing_queued_message.is_none()
            && self.composer.read(cx).value().is_empty();
        showing.then_some(text.as_str())
    }

    /// Put the suggestion in the composer, to be changed or sent. Answers
    /// whether there was one.
    fn take_suggestion(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(text) = self.suggestion(cx).map(str::to_string) else {
            return false;
        };
        self.suggested = None;
        self.fill_composer(text, window, cx);
        cx.stop_propagation();
        cx.notify();
        true
    }

    /// Say in the empty composer what it is for, or what is suggested.
    fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = match self.suggestion(cx) {
            Some(text) => rust_i18n::t!("composer.suggestion", text = text).to_string(),
            None => rust_i18n::t!("composer.placeholder").to_string(),
        };
        if self.placeholder != wanted {
            self.placeholder = wanted.clone();
            self.composer
                .update(cx, |state, cx| state.set_placeholder(wanted, window, cx));
        }
    }

    /// Show a sent prompt in the composer: the one before with `back`, the
    /// one after without. Only from an empty box, or while what is in it is
    /// still a prompt brought back; otherwise the key moves the caret.
    fn recall_prompt(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        let at = match &self.recalled {
            Some((at, shown)) if *shown == text => Some(*at),
            _ if text.is_empty() => None,
            _ => return,
        };
        if self.picker.is_some()
            || self.editing_prompt.is_some()
            || self.editing_queued_message.is_some()
        {
            return;
        }
        let outline = self.transcript.prompt_outline();
        let sent = outline.len();
        let next = ginka_ui::composer::recall(sent, at, back);
        if next == at {
            return;
        }
        cx.stop_propagation();
        self.recalled = next.and_then(|next| {
            self.transcript
                .prompt_outline()
                .nth(sent - 1 - next)
                .map(|(_, prompt)| (next, prompt.to_string()))
        });
        let shown = self
            .recalled
            .as_ref()
            .map(|(_, prompt)| prompt.clone())
            .unwrap_or_default();
        self.fill_composer(shown, window, cx);
        cx.notify();
    }

    /// Put the prompt being written aside, or bring the last one back into
    /// an empty composer. The daemon keeps them, for any conversation.
    fn on_stash_prompt(&mut self, _: &StashPrompt, window: &mut Window, cx: &mut Context<Self>) {
        if self.attachment_busy
            || self.editing_prompt.is_some()
            || self.editing_queued_message.is_some()
        {
            return;
        }
        let draft = self.composer.read(cx).value().to_string();
        let references = self
            .attachments
            .iter()
            .map(|attachment| attachment.attachment.reference.as_str())
            .collect::<Vec<_>>();
        let writing = ginka_ui::composer::submission(&draft, &references);
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let taking = writing.is_none();
            let done = cx
                .background_spawn(async move {
                    match writing {
                        Some(text) => link.stash_prompt(text).await.map(|_| String::new()),
                        None => link.take_stashed_prompt().await,
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                let text = match done {
                    Ok(text) => text,
                    Err(error) => return this.show_notice(error, cx),
                };
                if taking && text.is_empty() {
                    let none = rust_i18n::t!("composer.stash.empty").to_string();
                    return this.show_notice(none, cx);
                }
                // What was typed while the daemon answered is not written over.
                if this.composer.read(cx).value().as_ref() != draft {
                    if taking {
                        let text = format!("{}\n\n{text}", this.composer.read(cx).value());
                        this.composer
                            .update(cx, |state, cx| state.set_value(text, window, cx));
                    }
                    return;
                }
                this.composer
                    .update(cx, |state, cx| state.set_value(text, window, cx));
                this.composer_changed(window, cx);
                if !taking {
                    this.attachments.clear();
                    this.show_notice(rust_i18n::t!("composer.stash.kept").to_string(), cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Keep or forget what a model costs.
    fn set_model_price(
        &mut self,
        model: String,
        price: Option<ginka_protocol::model::ModelPrice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clear = price.is_some();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (set, json) = cx
                .background_spawn(async move {
                    let set = link.set_model_price(model, price).await;
                    (set, link.daemon_settings().await)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.model_prices = ginka_ui::daemon_settings::model_prices(&json);
                this.price_form.error = set.err();
                if clear && this.price_form.error.is_none() {
                    let form = &this.price_form;
                    for field in [&form.model, &form.input, &form.output] {
                        field.update(cx, |state, cx| state.set_value("", window, cx));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Take back something an agent may always do, and read what is left.
    fn forget_approval(&mut self, id: i64, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let left = cx
                .background_spawn(async move {
                    // One that is already gone is as good as forgotten.
                    link.forget_approval(id).await.ok();
                    link.approvals().await
                })
                .await;
            this.update(cx, |this, cx| {
                if let Ok(left) = left {
                    this.approvals = left;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Settings → Always allowed: what the reader said agents need not ask
    /// about again, each with the way to take it back.
    fn approvals_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let rows = self
            .approvals
            .iter()
            .map(|one| {
                let id = one.id;
                h_flex()
                    .w_full()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .child(one.subject.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .child(format!("{} · {}", one.project, one.agent)),
                    )
                    .child(
                        Button::new(SharedString::from(format!("approval-forget-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("settings.approvals.forget").to_string())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.forget_approval(id, cx)),
                            ),
                    )
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .py_2()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.approvals.note").to_string()),
            )
            .children(rows)
            .into_any_element()
    }

    /// Settings → Added models: each with the way to forget it. Nothing
    /// while there are none; they are added where models are chosen.
    fn added_models_settings(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tokens = Tokens::global(cx).clone();
        let rows = ginka_ui::models::added_models(&self.agents)
            .into_iter()
            .map(|(agent, model)| {
                let (agent_id, id) = (agent.id.clone(), model.id.clone());
                h_flex()
                    .w_full()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(model.label.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .child(agent.display_name.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("model-forget-{agent_id}-{id}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("notes.remove").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_added_model(agent_id.clone(), id.clone(), false, cx);
                            })),
                    )
            })
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .w_full()
                .py_2()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(rust_i18n::t!("settings.added_models.note").to_string()),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// Settings → Model prices: what the user set, and a form for another.
    fn prices_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let rows = self
            .model_prices
            .iter()
            .map(|(model, said)| {
                let forgotten = model.clone();
                h_flex()
                    .w_full()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(model.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_secondary)
                            .child(said.clone()),
                    )
                    .child(
                        Button::new(SharedString::from(format!("price-remove-{model}")))
                            .ghost()
                            .compact()
                            .label(rust_i18n::t!("notes.remove").to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_model_price(forgotten.clone(), None, window, cx);
                            })),
                    )
            })
            .collect::<Vec<_>>();
        v_flex()
            .w_full()
            .py_2()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.prices.note").to_string()),
            )
            .children(rows)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(ginka_ui::field::input(&self.price_form.model).in_card()),
                    )
                    .child(
                        div()
                            .w(px(100.))
                            .child(ginka_ui::field::input(&self.price_form.input).in_card()),
                    )
                    .child(
                        div()
                            .w(px(100.))
                            .child(ginka_ui::field::input(&self.price_form.output).in_card()),
                    )
                    .child(
                        Button::new("price-add")
                            .outline()
                            .small()
                            .label(rust_i18n::t!("settings.quick.add").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                let read = |field: &Entity<InputState>| {
                                    field.read(cx).value().trim().to_string()
                                };
                                let form = &this.price_form;
                                let model = read(&form.model);
                                let price = ginka_ui::daemon_settings::price;
                                let costs =
                                    price(&read(&form.input)).zip(price(&read(&form.output)));
                                match costs {
                                    Some((input, output)) if !model.is_empty() => {
                                        let price = ginka_protocol::model::ModelPrice {
                                            input,
                                            output,
                                            cache_read: None,
                                            cache_write: None,
                                        };
                                        this.set_model_price(model, Some(price), window, cx);
                                    }
                                    _ => {
                                        this.price_form.error = Some(
                                            rust_i18n::t!("settings.prices.invalid").to_string(),
                                        );
                                        cx.notify();
                                    }
                                }
                            })),
                    ),
            )
            .children(self.price_form.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
            .into_any_element()
    }

    /// Put a chosen command into the prompt in place of what was typed.
    fn choose_command(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        let completed = ginka_ui::transcript::complete_command(&text, name);
        self.fill_composer(completed, window, cx);
        self.picker = None;
        self.commands.clear();
        cx.notify();
    }

    /// Put a chosen skill into the prompt in place of what was typed.
    fn choose_skill(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        let completed = ginka_ui::transcript::complete_skill(&text, name);
        self.fill_composer(completed, window, cx);
        self.picker = None;
        self.skills.clear();
        cx.notify();
    }

    /// Put a chosen pull request into the prompt in place of what was typed.
    fn choose_pull_request(
        &mut self,
        reference: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.composer.read(cx).value().to_string();
        let completed = ginka_ui::transcript::complete_pull_request(&text, reference);
        self.fill_composer(completed, window, cx);
        self.picker = None;
        self.named_pull_requests.clear();
        cx.notify();
    }

    /// Make row `at` of the open picker the one Return takes.
    fn highlight(&mut self, at: usize) {
        self.picker_at = at;
        self.picker_scroll.scroll_to_item(at);
    }

    /// Move the highlighted row, if a picker with one is open.
    fn move_highlight(&mut self, up: bool, cx: &mut Context<Self>) -> bool {
        let rows = match self.picker {
            Some(Picker::Command) => self.commands.len(),
            Some(Picker::Mention) => self.mentions.len(),
            Some(Picker::Skill) => self.skills.len(),
            Some(Picker::PullRequest) => self.named_pull_requests.len(),
            Some(Picker::Model) => self.model_choices().len(),
            _ => return false,
        };
        self.highlight(ginka_ui::composer::step(self.picker_at, rows, up));
        cx.stop_propagation();
        cx.notify();
        true
    }

    /// Return with a picker open takes the highlighted row.
    fn take_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.picker_at;
        match self.picker {
            Some(Picker::Command) => {
                if let Some(name) = self.commands.get(at).map(|command| command.name.clone()) {
                    self.choose_command(&name, window, cx);
                }
            }
            Some(Picker::Mention) => {
                if let Some(path) = self.mentions.get(at).map(ginka_ui::mentions::Mention::text) {
                    self.choose_mention(&path, window, cx);
                }
            }
            Some(Picker::Skill) => {
                if let Some(name) = self.skills.get(at).map(|skill| skill.name.clone()) {
                    self.choose_skill(&name, window, cx);
                }
            }
            Some(Picker::PullRequest) => {
                if let Some(named) = self.named_pull_requests.get(at) {
                    let reference = named.reference.clone();
                    self.choose_pull_request(&reference, window, cx);
                }
            }
            Some(Picker::Model) => {
                if let Some(choice) = self.model_choices().into_iter().nth(at) {
                    self.take_model(choice, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Put `text` in the composer with the caret after it, where the reader
    /// goes on typing.
    fn fill_composer(&self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |state, cx| {
            let end = text.len();
            state.set_value(text, window, cx);
            state.set_selected_range(end..end, cx);
        });
    }

    /// Put a chosen file into the prompt in place of what was typed.
    fn choose_mention(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().to_string();
        let completed = ginka_ui::transcript::complete_mention(&text, path);
        self.fill_composer(completed, window, cx);
        self.picker = None;
        self.mentions.clear();
        cx.notify();
    }

    /// Aim the chat at a project — or at none — from the composer.
    ///
    /// It starts a new conversation rather than moving the one on screen: an
    /// answer belongs to the worktree it was produced in, and a chat that
    /// changed project under a finished transcript would be claiming otherwise.
    fn choose_project(
        &mut self,
        project: Option<ProjectName>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker = None;
        self.start_new_chat(project, window, cx);
    }

    /// Show the conversation that was asked for, once its workspace is the one
    /// on screen and its conversations are known.
    fn show_pending_conversation(&mut self, cx: &mut Context<Self>) {
        let Some((workspace, session)) = self.pending_conversation.clone() else {
            return;
        };
        if self.session.as_ref().map(|row| &row.workspace) != Some(&workspace) {
            // The reader went elsewhere, unless it is still on its way, or
            // about to be handed to the window that has it.
            let sidebar = self.sidebar.read(cx);
            if sidebar.selection() != Some(&workspace) && sidebar.holds().here(&workspace) {
                self.pending_conversation = None;
            }
            return;
        }
        // One started a moment ago is listed by the next refresh.
        if !self
            .workspace_sessions
            .iter()
            .any(|known| known.id == session)
        {
            return;
        }
        self.pending_conversation = None;
        if self.shown_session() != Some(&session) {
            self.show_conversation(&session, cx);
        }
    }

    /// Open a `ginka://` link: at its conversation, or at a new one. Its prompt
    /// goes into the composer and no further, and never over a draft.
    fn open_link(&mut self, link: String, window: &mut Window, cx: &mut Context<Self>) {
        let daemon = self.link.clone();
        let again = link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let asking = daemon.clone();
            let found = cx
                .background_spawn(async move { asking.open_link(link).await })
                .await;
            let target = match found {
                Ok(target) => target,
                Err(error) => {
                    this.update(cx, |this, cx| this.show_notice(error, cx)).ok();
                    return;
                }
            };
            let Some(workspace) = target.workspace.clone() else {
                this.update_in(cx, |this, window, cx| {
                    this.start_from_link(target, window, cx)
                })
                .ok();
                return;
            };
            if this
                .update(cx, |this, cx| this.link_to_popout(&workspace, again, cx))
                .unwrap_or(true)
            {
                return;
            }
            // The draft is the workspace's and the daemon's, so the prompt is
            // put there first and read with the workspace.
            let shown = this
                .read_with(cx, |this, cx| {
                    let here = this.session.as_ref().map(|row| &row.workspace) == Some(&workspace);
                    here.then(|| this.composer.read(cx).value().to_string())
                })
                .ok()
                .flatten();
            let on_screen = shown.is_some();
            let draft = match shown {
                Some(draft) => draft,
                None => {
                    let (asking, of) = (daemon.clone(), workspace.clone());
                    cx.background_spawn(async move { asking.draft(&of).await })
                        .await
                }
            };
            let prompt = target.prompt.clone().unwrap_or_default();
            let kept = !prompt.is_empty() && !draft.trim().is_empty() && draft != prompt;
            if !prompt.is_empty() && !kept && !on_screen {
                let (of, text) = (workspace.clone(), prompt.clone());
                cx.background_spawn(async move { daemon.save_draft(&of, text).await })
                    .await;
            }
            this.update_in(cx, |this, window, cx| {
                this.pending_conversation = target
                    .session
                    .clone()
                    .map(|session| (workspace.clone(), session));
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
                if on_screen {
                    // After what coming back from another place sets off,
                    // which puts the workspace's newest conversation there.
                    cx.defer_in(window, move |this, window, cx| {
                        this.show_pending_conversation(cx);
                        if !prompt.is_empty() && !kept {
                            this.fill_composer(prompt, window, cx);
                        }
                    });
                }
                // What a conversation runs on is its own; only what the
                // reader would miss is said.
                let cleaned = target.cleaned && !kept;
                if let Some(text) = ginka_ui::links::notice(&[], cleaned, kept) {
                    this.show_notice(text, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A new conversation as a link asks for it, for the reader to send.
    fn start_from_link(
        &mut self,
        target: ginka_protocol::model::LinkTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A draft without a workspace is kept nowhere but in the composer.
        if self.session.is_none() && !self.composer.read(cx).value().trim().is_empty() {
            let text = rust_i18n::t!("link.draft_kept").to_string();
            return self.show_notice(text, cx);
        }
        let start = ginka_ui::links::start(&target, &self.agents);
        self.start_new_chat(target.project, window, cx);
        if let Some(agent) = start.agent {
            self.choose_agent(agent);
            // Not remembered: a link does not change what the reader starts
            // with next time.
            self.chosen_model = start.model;
        }
        if let Some(prompt) = target.prompt {
            self.fill_composer(prompt, window, cx);
        }
        if let Some(text) = ginka_ui::links::notice(&start.missing, target.cleaned, false) {
            self.show_notice(text, cx);
        }
        cx.notify();
    }

    /// Copy a link to the conversation on screen.
    fn copy_conversation_link(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.shown_session().cloned() else {
            return;
        };
        let wanted = ginka_protocol::rpc::Request::MakeLink {
            session: Some(session),
            prompt: None,
            workspace: None,
            project: None,
            agent: None,
            model: None,
        };
        self.copy_link(wanted, cx);
    }

    /// Copy what is in the composer as a link; `placed` names the repository,
    /// the agent and the model too.
    fn copy_prompt_link(&mut self, placed: bool, cx: &mut Context<Self>) {
        let prompt = self.composer.read(cx).value().to_string();
        let agent = self.agent_to_start().filter(|_| placed);
        let model = self.selected_model().filter(|_| placed);
        let wanted = ginka_protocol::rpc::Request::MakeLink {
            session: None,
            prompt: Some(prompt),
            workspace: None,
            project: self.target_project.clone().filter(|_| placed),
            agent,
            model: model.map(|model| model.id),
        };
        self.copy_link(wanted, cx);
    }

    fn copy_link(&mut self, wanted: ginka_protocol::rpc::Request, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let made = cx
                .background_spawn(async move { link.make_link(wanted).await })
                .await;
            this.update(cx, |this, cx| {
                let notice = match made {
                    Ok(link) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        rust_i18n::t!("link.copied").to_string()
                    }
                    Err(error) => error,
                };
                this.show_notice(notice, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Take a picked conversation: an aside to the one on screen opens over
    /// it, and any other is gone to.
    fn choose_conversation(&mut self, id: &SessionId, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_session();
        let aside = self
            .workspace_sessions
            .iter()
            .find(|session| &session.id == id)
            .filter(|session| ginka_ui::side_chat::opens_over(session, shown))
            .cloned();
        match aside {
            Some(aside) => {
                self.picker = None;
                self.open_side_chat(aside, window, cx);
            }
            None => self.show_conversation(id, cx),
        }
    }

    /// Show another conversation without changing its workspace.
    fn show_conversation(&mut self, id: &SessionId, cx: &mut Context<Self>) {
        let Some(session) = self
            .workspace_sessions
            .iter()
            .find(|session| &session.id == id)
        else {
            return;
        };
        if let Some(row) = self.session.as_mut() {
            row.select_session(session);
        }
        self.transcript = Transcript::new();
        self.transcript_of = Some(id.clone());
        self.transcript_search = None;
        self.session_state = Some(session.state);
        self.picker = None;
        let link = self.link.clone();
        let session_id = id.clone();
        cx.spawn(async move |this, cx| {
            pull_transcript(&this, &link, session_id, cx).await.ok();
        })
        .detach();
        self.refresh_queue(cx);
        cx.notify();
    }

    /// Open a picker, or close it if it is the one already open.
    fn toggle_picker(&mut self, picker: Picker, cx: &mut Context<Self>) {
        self.picker = (self.picker != Some(picker)).then_some(picker);
        cx.notify();
    }

    /// Whether the composer speaks to a conversation that exists, so picking an
    /// access mode changes that one rather than the next.
    fn changes_access(&self) -> bool {
        !self.start_fresh
            && self
                .session
                .as_ref()
                .is_some_and(|row| row.session.is_some())
    }

    /// The access mode the next turn runs under, or `None` when it is not the
    /// reader's to change: a chat channel sets its conversations'.
    fn shown_access(&self) -> Option<ginka_protocol::AccessMode> {
        if self.changes_access() {
            self.session.as_ref().and_then(|row| row.access_mode)
        } else {
            Some(self.settings.recent_access())
        }
    }

    /// Take a picked access mode: for the conversation shown, if there is one,
    /// and for the ones started after it.
    fn choose_access(&mut self, mode: ginka_protocol::AccessMode, cx: &mut Context<Self>) {
        let changes = self.changes_access();
        let shown = self.session.as_mut().filter(|_| changes);
        let Some((row, session)) =
            shown.and_then(|row| row.session.clone().map(|session| (row, session)))
        else {
            self.settings.remember_access(mode);
            self.persist();
            cx.notify();
            return;
        };
        let previous = row.access_mode.replace(mode);
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = session.clone();
            let changed = cx
                .background_spawn(async move { link.set_session_access(asked, mode).await })
                .await;
            this.update(cx, |this, cx| {
                // A newer pick, or another conversation, settles itself.
                let row = this.session.as_mut().filter(|row| {
                    row.session.as_ref() == Some(&session) && row.access_mode == Some(mode)
                });
                if changed.is_some() {
                    this.settings.remember_access(mode);
                    this.persist();
                } else if let Some(row) = row {
                    row.access_mode = previous;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The access chip: what the agent may touch from its next turn on, and the
    /// way to change it. Absent where it is not the reader's to change, since a
    /// chip that could not be changed would read as one that could.
    fn access_chip_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let mode = self.shown_access()?;
        let open = self.picker == Some(Picker::Access);
        let flyout = open.then(|| chip_flyout(self.access_card(cx)));
        let tokens = Tokens::global(cx).clone();
        let colour = access_colour(mode, tokens.colors().text_secondary, &tokens);
        Some(
            div().relative().children(flyout).child(
                h_flex()
                    .id("access-chip")
                    .h(px(28.))
                    .px(px(9.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .when(open, |this| this.bg(tokens.colors().row_active()))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .when(!open, |this| {
                        this.tooltip(|window, cx| {
                            Tooltip::new(rust_i18n::t!("composer.access.pick").to_string())
                                .build(window, cx)
                        })
                    })
                    .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                        this.picker_chip_hovered = *hovered;
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Access, cx)))
                    .child(access_icon(mode).size(px(13.)).text_color(colour))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(colour)
                            .child(access_label(mode)),
                    )
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.))
                        .text_color(tokens.colors().text_muted),
                    ),
            ),
        )
    }

    /// What the agent may do without asking, each mode with what it means:
    /// the choice is about consequences, so the consequence is on the row.
    fn access_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let current = self.shown_access();
        // The turn that is running was launched with its mode.
        let is_later = self.changes_access() && self.is_working();
        let rows = ginka_protocol::AccessMode::ALL.into_iter().map(|mode| {
            let chosen = current == Some(mode);
            h_flex()
                .id(SharedString::from(format!(
                    "access-option:{}",
                    mode.as_str()
                )))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .gap(px(10.))
                .items_center()
                .rounded(px(tokens.radius.control))
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_active()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.picker = None;
                    this.choose_access(mode, cx);
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_medium()
                                .text_color(access_colour(
                                    mode,
                                    tokens.colors().text_primary,
                                    &tokens,
                                ))
                                .child(access_label(mode)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(tokens.colors().text_muted)
                                .child(access_note(mode)),
                        ),
                )
                .children(chosen.then(|| {
                    Icon::new(IconName::Check)
                        .size_4()
                        .flex_shrink_0()
                        .text_color(access_colour(mode, tokens.colors().text_primary, &tokens))
                }))
        });
        v_flex()
            .w(px(380.))
            .p_1()
            .gap_0p5()
            .rounded(px(tokens.radius.surface))
            .bg(tokens.colors().menu_gradient())
            .border_1()
            .border_color(tokens.colors().border_strong)
            .shadow(tokens.colors().float_shadow())
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if !this.picker_chip_hovered {
                    this.picker = None;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(4.))
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("composer.access.title").to_string()),
            )
            .children(rows)
            .children(is_later.then(|| {
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("composer.access.next_turn").to_string())
            }))
            .into_any_element()
    }

    /// The agent chip, which is also how the agent is changed.
    fn agent_chip_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx);
        div()
            .rounded(px(tokens.radius.control))
            .id("agent-chip")
            .role(gpui::Role::Button)
            .aria_label(rust_i18n::t!("composer.agent.pick").to_string())
            .focusable()
            .tab_stop(true)
            .focus_visible(|style| style.bg(tokens.colors().row_active()))
            .when(self.picker == Some(Picker::Agent), |el| {
                el.bg(tokens.colors().row_active())
            })
            .cursor_pointer()
            .tooltip(|window, cx| {
                Tooltip::new(rust_i18n::t!("composer.agent.pick").to_string()).build(window, cx)
            })
            .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Agent, cx)))
            .child(self.agent_chip(cx))
    }

    /// The login the next prompt runs on.
    ///
    /// A conversation stays on the login it started on — the vendor's thread
    /// lives in that login's directory — so while one is being continued the
    /// answer is its account. A fresh chat takes what the reader picked, or
    /// the provider's persisted active account.
    fn account_to_start(&self) -> Option<&ginka_protocol::model::Account> {
        let provider = self.agent_to_start()?;
        let continuing = self
            .session
            .as_ref()
            .filter(|row| row.session.is_some() && !self.start_fresh)
            .and_then(|row| row.account.as_ref());
        ginka_ui::accounts::account_to_start(
            &self.accounts,
            &provider,
            continuing.or(self.chosen_account.as_ref()),
        )
    }

    /// What a login's row says beside its name: the tightest window and the
    /// reading's age, or that it is signed out, or that nothing is known.
    fn account_note(&self, account: &ginka_protocol::model::Account, now: i64) -> Option<String> {
        if account.signed_in == Some(false) {
            return Some(rust_i18n::t!("composer.agent.signed_out").to_string());
        }
        let snapshot = ginka_ui::accounts::snapshot_of(&self.plans, &account.id);
        match ginka_ui::accounts::headroom(snapshot, now) {
            Some(headroom) => {
                let mut parts = vec![headroom.summary()];
                if headroom.exhausted {
                    parts.push(rust_i18n::t!("composer.account.at_wall").to_string());
                }
                if !headroom.reset.is_empty() {
                    parts.push(headroom.reset.clone());
                }
                parts.push(
                    rust_i18n::t!(
                        "composer.account.age",
                        age = ginka_ui::workspace::relative_age(now, now - headroom.age)
                    )
                    .to_string(),
                );
                Some(parts.join(" · "))
            }
            None => Some(rust_i18n::t!("composer.account.no_reading").to_string()),
        }
    }

    /// Ask the daemon for a fresh reading of every login of the chosen
    /// provider whose reading is missing or older than the shortest window.
    ///
    /// On opening the picker rather than on a timer: a quota is cheap to
    /// observe from the traffic that spends it, and a request when the number
    /// is wanted is the one active refresh the design allows.
    fn refresh_stale_accounts(&self, cx: &mut Context<Self>) {
        let Some(provider) = self.agent_to_start() else {
            return;
        };
        let now = crate::daemon::now();
        let stale: Vec<ginka_protocol::AccountId> =
            ginka_ui::accounts::accounts_for(&self.accounts, &provider)
                .into_iter()
                .filter(|account| account.signed_in != Some(false))
                .filter(|account| {
                    ginka_ui::accounts::wants_refresh(
                        ginka_ui::accounts::snapshot_of(&self.plans, &account.id),
                        now,
                    )
                })
                .map(|account| account.id.clone())
                .collect();
        for account in stale {
            let link = self.link.clone();
            cx.background_spawn(async move {
                // The daemon pushes the reading; nothing to do with the
                // answer here.
                let _ = link.refresh_plan(&account).await;
            })
            .detach();
        }
    }

    /// The account chip, present only when the chosen agent has more than
    /// one login: a chip that could only restate the agent chip is noise.
    fn account_chip_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let provider = self.agent_to_start()?;
        if !ginka_ui::accounts::offers_choice(&self.accounts, &provider) {
            return None;
        }
        let account = self.account_to_start()?;
        let tokens = Tokens::global(cx);
        let now = crate::daemon::now();
        let headroom = ginka_ui::accounts::headroom(
            ginka_ui::accounts::snapshot_of(&self.plans, &account.id),
            now,
        );
        let (note, colour) = match (&headroom, account.signed_in) {
            (_, Some(false)) => (
                Some(rust_i18n::t!("composer.agent.signed_out").to_string()),
                tokens.colors().status_attention,
            ),
            (Some(headroom), _) if headroom.exhausted => (
                Some(format!(
                    "{} · {}",
                    headroom.summary(),
                    rust_i18n::t!("composer.account.at_wall")
                )),
                tokens.colors().status_attention,
            ),
            (Some(headroom), _) => (Some(headroom.summary()), tokens.colors().text_secondary),
            (None, _) => (None, tokens.colors().text_secondary),
        };
        // Near the wall, name a login with room — in words beside the
        // number; switching stays the reader's click.
        let note =
            match ginka_ui::accounts::suggest_account(&self.accounts, &self.plans, account, now) {
                Some(other) => Some(format!(
                    "{} · {}",
                    note.unwrap_or_default(),
                    rust_i18n::t!("composer.account.suggest", account = other.label.clone())
                )),
                None => note,
            };
        let label = account.label.clone();

        Some(
            h_flex()
                .id("account-chip")
                .role(gpui::Role::Button)
                .focusable()
                .tab_stop(true)
                .focus_visible(|style| style.bg(tokens.colors().row_active()))
                .when(self.picker == Some(Picker::Account), |el| {
                    el.bg(tokens.colors().row_active())
                })
                .h(px(28.))
                .px(px(9.))
                .gap(px(6.))
                .items_center()
                .rounded(px(tokens.radius.control))
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .tooltip(|window, cx| {
                    Tooltip::new(rust_i18n::t!("composer.account.pick").to_string())
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    if this.picker != Some(Picker::Account) {
                        this.refresh_stale_accounts(cx);
                    }
                    this.toggle_picker(Picker::Account, cx)
                }))
                .child(div().text_size(px(12.)).text_color(colour).child(label))
                .children(note.map(|note| {
                    div()
                        .text_size(px(12.))
                        .text_color(colour)
                        .child(format!("· {note}"))
                }))
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(12.))
                        .text_color(tokens.colors().text_muted),
                ),
        )
    }

    /// The active login's tightest usage window, even when there is only one
    /// login and therefore no account picker chip.
    ///
    /// Turn events update this passively. Clicking asks the daemon for an
    /// explicit fresh reading; there is deliberately no background quota
    /// polling (`docs/accounts.md` §7).
    fn usage_chip_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let account = self.account_to_start()?;
        if account.signed_in == Some(false) {
            return None;
        }
        let tokens = Tokens::global(cx);
        let headroom = ginka_ui::accounts::headroom(
            ginka_ui::accounts::snapshot_of(&self.plans, &account.id),
            crate::daemon::now(),
        );
        let token_count = ginka_ui::reports::session_token_count(&self.transcript.usage());
        let context = self
            .transcript
            .context_usage()
            .as_ref()
            .map(ginka_ui::reports::context_window_summary);
        let exhausted = headroom.as_ref().is_some_and(|headroom| headroom.exhausted);
        let headroom_label = headroom.as_ref().map(|headroom| {
            if headroom.exhausted {
                format!(
                    "{} · {}",
                    headroom.summary(),
                    rust_i18n::t!("composer.account.at_wall")
                )
            } else {
                headroom.summary()
            }
        });
        let mut labels = Vec::new();
        if let Some(context) = context {
            labels.push(rust_i18n::t!("composer.usage.context", summary = context).to_string());
        }
        if let Some(count) = token_count {
            labels.push(rust_i18n::t!("composer.usage.tokens", count = count).to_string());
        }
        if let Some(headroom) = headroom_label {
            labels.push(headroom);
        }
        // Before anything is known there is nothing to say: a dash took the
        // place of a word beside the button that sends.
        if labels.is_empty() {
            return None;
        }
        let label = labels.join(" · ");
        let account = account.id.clone();

        Some(
            h_flex()
                .id("usage-chip")
                .h(px(28.))
                .px(px(9.))
                .gap(px(6.))
                .items_center()
                .rounded(px(tokens.radius.control))
                .text_size(px(12.))
                .text_color(if exhausted {
                    tokens.colors().status_attention
                } else {
                    tokens.colors().text_secondary
                })
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .tooltip(|window, cx| {
                    Tooltip::new(rust_i18n::t!("composer.usage.refresh").to_string())
                        .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    let link = this.link.clone();
                    let account = account.clone();
                    cx.background_spawn(async move {
                        let _ = link.refresh_plan(&account).await;
                    })
                    .detach();
                }))
                .child(label),
        )
    }

    /// Manual context compaction, only when the provider explicitly reported
    /// support and no turn can be interrupted by it.
    fn compact_context_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let session = self.transcript_of.clone()?;
        let busy = self.is_working()
            || matches!(
                self.session_state,
                Some(SessionState::Starting | SessionState::Running | SessionState::AwaitingInput)
            );
        if !ginka_ui::reports::can_compact_context(self.transcript.context_usage().as_ref(), busy) {
            return None;
        }

        Some(
            Button::new("compact-context")
                .ghost()
                .compact()
                .tooltip(rust_i18n::t!("composer.usage.compact_tooltip").to_string())
                .label(rust_i18n::t!("composer.usage.compact").to_string())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let link = this.link.clone();
                    let session = session.clone();
                    cx.background_spawn(async move {
                        let _ = link.compact_session(&session).await;
                    })
                    .detach();
                })),
        )
    }

    /// The agent picker's rows: every agent this machine has, then a way to
    /// add a login for the chosen one, so the first second login is
    /// reachable before there is an account chip to open.
    fn agent_rows(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = self
            .agents
            .iter()
            .map(|agent| {
                let id = agent.id.clone();
                let chosen = self.chosen_agent.as_deref() == Some(agent.id.as_str());
                let note = if !agent.installed {
                    Some(rust_i18n::t!("composer.agent.missing").to_string())
                } else if agent.authenticated == Some(false) {
                    Some(rust_i18n::t!("composer.agent.signed_out").to_string())
                } else {
                    agent.version.clone()
                };
                self.picker_row(
                    SharedString::from(format!("agent-option:{}", agent.id)),
                    agent.display_name.clone(),
                    note,
                    chosen,
                    cx.listener(move |this, _, _, cx| {
                        this.choose_agent(id.clone());
                        this.picker = None;
                        cx.notify();
                    }),
                    cx,
                )
            })
            .collect();
        rows.extend(self.add_login_row(cx));
        rows
    }

    /// The account picker's rows: the provider's logins, each with its
    /// headroom or its state — the numbers beside the choice are what make a
    /// router unnecessary (`docs/accounts.md` §7) — and a way to add one.
    fn account_rows(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let provider = self.agent_to_start().unwrap_or_default();
        let current = self.account_to_start().map(|account| account.id.clone());
        let now = crate::daemon::now();
        let mut rows: Vec<AnyElement> = ginka_ui::accounts::accounts_for(&self.accounts, &provider)
            .into_iter()
            .map(|account| {
                let id = account.id.clone();
                let signed_out = account.signed_in == Some(false);
                // Who the login is comes first: two logins of one provider
                // are told apart by their email, not by their headroom.
                let who = account
                    .identity
                    .as_ref()
                    .and_then(|identity| identity.summary());
                let note = match (who, self.account_note(account, now)) {
                    (Some(who), Some(note)) => Some(format!("{who} · {note}")),
                    (who, note) => who.or(note),
                };
                let note = if account.shared {
                    note
                } else {
                    let apart = rust_i18n::t!("composer.account.apart").to_string();
                    Some(note.map_or(apart.clone(), |note| format!("{note} · {apart}")))
                };
                self.picker_row(
                    SharedString::from(format!("account-option:{}", account.id.0)),
                    account.label.clone(),
                    note,
                    current.as_ref() == Some(&account.id),
                    cx.listener(move |this, _, window, cx| {
                        this.chosen_account = Some(id.clone());
                        this.picker = None;
                        this.use_account(id.clone(), cx);
                        // Choosing a login that is signed out is asking to
                        // sign in: the vendor's own command opens in the
                        // dock, pointed at the login's directory.
                        if signed_out {
                            this.sign_in(id.clone(), window, cx);
                        }
                        cx.notify();
                    }),
                    cx,
                )
            })
            .collect();
        rows.extend(self.add_login_row(cx));
        rows
    }

    /// Use a login from here on: for new conversations, and for the one on
    /// screen, which carries on where it was (`docs/accounts.md` §5).
    fn use_account(&mut self, account: ginka_protocol::AccountId, cx: &mut Context<Self>) {
        let link = self.link.clone();
        let continuing = self
            .session
            .as_ref()
            .filter(|row| !self.start_fresh && row.account.as_ref() != Some(&account))
            .and_then(|row| row.session.clone());
        let label = self
            .accounts
            .iter()
            .find(|known| known.id == account)
            .map_or_else(|| account.0.clone(), |known| known.label.clone());
        cx.spawn(async move |this, cx| {
            let switched = cx
                .background_spawn(async move {
                    let _ = link.select_account(&account).await;
                    match continuing {
                        Some(session) => {
                            Some(link.switch_account(&session, &account).await.map(|_| ()))
                        }
                        None => None,
                    }
                })
                .await;
            let notice = match switched {
                None => return,
                Some(Ok(())) => {
                    rust_i18n::t!("composer.account.switched", account = label).to_string()
                }
                // Still working, most likely: the conversation stays where
                // it is, and the next one runs on the login chosen.
                Some(Err(error)) => error,
            };
            this.update(cx, |this, cx| this.show_notice(notice, cx))
                .ok();
        })
        .detach();
    }

    /// The row that opens the add-login dialog for the chosen agent.
    fn add_login_row(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let provider = self.agent_to_start()?;
        let display = self
            .agents
            .iter()
            .find(|agent| agent.id == provider)
            .map(|agent| agent.display_name.clone())
            .unwrap_or_else(|| provider.clone());
        Some(self.picker_row(
            SharedString::from("account-option:add"),
            rust_i18n::t!("composer.account.add", agent = display).to_string(),
            None,
            false,
            cx.listener(move |this, _, window, cx| {
                this.picker = None;
                this.open_add_account(provider.clone(), window, cx);
            }),
            cx,
        ))
    }

    /// Open the dialog that adds a login for `provider`.
    fn open_add_account(&mut self, provider: String, window: &mut Window, cx: &mut Context<Self>) {
        let id = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.account.add.id").to_string())
        });
        let label = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.account.add.label").to_string())
        });
        let home = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("composer.account.add.home").to_string())
        });
        id.read(cx).focus_handle(cx).focus(window, cx);
        self.add_account = Some(AddAccount {
            provider,
            id,
            label,
            home,
            shared: true,
            error: None,
            busy: false,
        });
        cx.notify();
    }

    /// Send the dialog's login to the daemon, and close it when the daemon
    /// took it — or show what the daemon said when it did not.
    fn submit_add_account(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.add_account.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        let typed_id = dialog.id.read(cx).value().to_string();
        let typed_label = dialog.label.read(cx).value().to_string();
        let typed_home = dialog.home.read(cx).value().trim().to_string();
        let home = (!typed_home.is_empty()).then(|| expand_home(&typed_home));
        let isolated = !dialog.shared;
        let Some(provider) = ginka_protocol::ProviderKind::parse(&dialog.provider) else {
            dialog.error = Some(rust_i18n::t!("composer.account.add.no_provider").to_string());
            cx.notify();
            return;
        };
        dialog.busy = true;
        dialog.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let id = ginka_protocol::AccountId(typed_id.trim().to_string());
            let label = if typed_label.trim().is_empty() {
                id.0.clone()
            } else {
                typed_label.trim().to_string()
            };
            let added = cx
                .background_spawn(async move {
                    let added = link.add_account(id, provider, label, home, isolated).await;
                    if let Ok(account) = &added {
                        // A newly added login is the one the reader is about
                        // to sign into, so future conversations should adopt it.
                        let _ = link.select_account(&account.id).await;
                    }
                    added
                })
                .await;
            this.update(cx, |this, cx| {
                match added {
                    Ok(account) => {
                        this.add_account = None;
                        this.chosen_account = Some(account.id.clone());
                        // The list is re-read on the daemon's push; adopting
                        // the record now is what lets the chip say it before
                        // the push lands.
                        this.accounts.push(account);
                    }
                    Err(message) => {
                        if let Some(dialog) = this.add_account.as_mut() {
                            dialog.busy = false;
                            dialog.error = Some(message);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Escape closes the dialog and Return submits it, from either field.
    fn add_account_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.add_account = None;
                cx.notify();
            }
            "enter" => self.submit_add_account(cx),
            _ => {}
        }
    }

    /// Escape closes the project dialog and Return creates it when complete.
    fn add_project_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.add_project = None;
                cx.notify();
            }
            "enter" => self.submit_add_project(window, cx),
            _ => {}
        }
    }

    /// Image annotation stays in application chrome and produces one safe,
    /// self-contained SVG that follows the ordinary attachment path.
    fn image_markup_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let markup = self.image_markup.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let preview = markup.preview.clone();
        let capture_size = markup.capture_size;
        let selected_tool = markup.tool;
        let text_input = markup.text.clone();
        let shapes = markup.document.shapes().to_vec();
        let active = markup.document.active().cloned();
        let shell = cx.entity();
        let has_marks = !shapes.is_empty();
        let busy = self.attachment_busy;
        let tool_buttons = ginka_ui::markup::MarkupTool::ALL
            .iter()
            .copied()
            .map(|tool| {
                Button::new(SharedString::from(format!("markup-tool-{}", tool.label())))
                    .compact()
                    .when(tool != selected_tool, |button| button.ghost())
                    .label(markup_tool_label(tool))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(markup) = this.image_markup.as_mut() {
                            markup.tool = tool;
                            markup.drawing = false;
                        }
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(tokens.colors().bg_window.opacity(0.82))
                .child(
                    v_flex()
                        .id("image-markup-dialog")
                        .w(px(920.))
                        .max_w_full()
                        .p_4()
                        .gap_3()
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_lg()
                                        .font_semibold()
                                        .child(rust_i18n::t!("composer.markup.title").to_string()),
                                )
                                .child(
                                    Button::new("close-image-markup")
                                        .disabled(busy)
                                        .ghost()
                                        .compact()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.image_markup = None;
                                            this.surfaces.update(cx, |surfaces, cx| {
                                                surfaces.suspend_browser(false, cx)
                                            });
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1()
                                .children(tool_buttons)
                                .when(selected_tool == ginka_ui::markup::MarkupTool::Text, |row| {
                                    row.child(
                                        div()
                                            .ml_2()
                                            .flex_1()
                                            .child(ginka_ui::field::input(&text_input)),
                                    )
                                })
                                .child(div().flex_1())
                                .child(
                                    Button::new("undo-image-markup")
                                        .ghost()
                                        .compact()
                                        .label(rust_i18n::t!("composer.markup.undo").to_string())
                                        .disabled(!has_marks)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(markup) = this.image_markup.as_mut() {
                                                markup.document.undo();
                                            }
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("clear-image-markup")
                                        .ghost()
                                        .compact()
                                        .label(rust_i18n::t!("composer.markup.clear").to_string())
                                        .disabled(!has_marks)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(markup) = this.image_markup.as_mut() {
                                                markup.document.clear();
                                            }
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .relative()
                                .map(|canvas| match capture_size {
                                    Some(size) => canvas
                                        .w(size.width)
                                        .h(size.height)
                                        .mx_auto()
                                        .flex_shrink_0(),
                                    None => canvas.w_full().h(px(500.)),
                                })
                                .overflow_hidden()
                                .rounded(px(tokens.radius.control))
                                .bg(tokens.colors().bg_window)
                                .cursor_crosshair()
                                .child(
                                    img(preview)
                                        .absolute()
                                        .size_full()
                                        .object_fit(ObjectFit::Fill),
                                )
                                .child(
                                    canvas(
                                        move |_, _, _| {},
                                        move |bounds, _, window, _| {
                                            for shape in &shapes {
                                                paint_markup_shape(shape, bounds, window);
                                            }
                                            if let Some(shape) = &active {
                                                paint_markup_shape(shape, bounds, window);
                                            }
                                        },
                                    )
                                    .absolute()
                                    .size_full(),
                                )
                                .on_prepaint(move |bounds, _, cx| {
                                    shell.update(cx, |this, _| {
                                        if let Some(markup) = this.image_markup.as_mut() {
                                            markup.canvas_bounds = bounds;
                                        }
                                    });
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                        this.begin_markup(event, cx)
                                    }),
                                )
                                .on_mouse_move(cx.listener(
                                    |this, event: &MouseMoveEvent, _, cx| {
                                        this.extend_markup(event, cx)
                                    },
                                ))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &MouseUpEvent, _, cx| {
                                        this.finish_markup(event, cx)
                                    }),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .justify_end()
                                .gap_2()
                                .children(self.attachment_error.clone().map(|error| {
                                    div()
                                        .flex_1()
                                        .text_sm()
                                        .text_color(tokens.colors().status_attention)
                                        .child(error)
                                }))
                                .child(
                                    Button::new("cancel-image-markup")
                                        .disabled(busy)
                                        .ghost()
                                        .label(rust_i18n::t!("composer.markup.cancel").to_string())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.image_markup = None;
                                            this.surfaces.update(cx, |surfaces, cx| {
                                                surfaces.suspend_browser(false, cx)
                                            });
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("attach-image-markup")
                                        .primary()
                                        .label(rust_i18n::t!("composer.markup.attach").to_string())
                                        .disabled(!has_marks || busy)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_image_markup(cx)
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The project dialog: what it is made from, and what it is called.
    ///
    /// The name, then the source, each under its label. Where the source comes
    /// from is a menu inside the empty box, and beside the label once the box
    /// has something in it.
    fn add_project_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.add_project.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        let (editing, cloning) = (dialog.editing.is_some(), dialog.cloning);
        let ready = !dialog.busy
            && if cloning {
                !dialog.url.read(cx).value().trim().is_empty()
            } else {
                dialog.folders.main().is_some() || dialog.typed_folder(cx).is_some()
            };
        // Shortens paths of this machine only.
        let home = std::env::home_dir().filter(|_| self.local_paths);
        let line = || {
            h_flex()
                .w_full()
                .min_h(px(40.))
                .pl(px(12.))
                .pr(px(8.))
                .gap(px(10.))
                .items_center()
                .text_size(px(13.))
        };
        let ruled = |row: gpui::Div| row.border_t_1().border_color(colors.border_subtle);
        let several = !dialog.folders.others().is_empty();
        // Nothing chosen, and this machine's picker to choose with.
        let bare = !cloning && dialog.folders.main().is_none() && dialog.typed.is_none();
        let sources = if cloning {
            let into = dialog.into.as_ref().map_or_else(
                || rust_i18n::t!("project.add.url.into.own").to_string(),
                |path| short_path(path, home.as_deref()),
            );
            v_flex()
                .w_full()
                .gap_4()
                .child(
                    ginka_ui::field::input(&dialog.url)
                        .in_dialog()
                        .leading(Icon::new(IconName::Globe))
                        .disabled(dialog.busy),
                )
                .child(chrome::labelled(
                    rust_i18n::t!("project.add.url.into").to_string(),
                    ginka_ui::field::boxed(false, cx).child(
                        line()
                            .min_h(px(34.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(colors.text_secondary)
                                    .child(into),
                            )
                            // Nobody can point at a folder of another machine.
                            .when(self.local_paths, |this| {
                                this.child(
                                    Button::new("choose-clone-folder")
                                        .ghost()
                                        .xsmall()
                                        .label(rust_i18n::t!("project.add.url.choose").to_string())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.choose_project_folders(window, cx)
                                        })),
                                )
                            }),
                    ),
                    cx,
                ))
        } else if bare {
            v_flex().child(
                ginka_ui::field::boxed(false, cx)
                    .py_5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .children(self.project_source_menu(cx))
                    .child(
                        Button::new("choose-project-folders")
                            .small()
                            .ghost()
                            .bg(colors.row_active())
                            .icon(Icon::empty().path(ginka_ui::assets::icon::FOLDER_PLUS))
                            .label(rust_i18n::t!("project.add.folders.choose").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                // Return in a field submits; here it opens the picker.
                                cx.stop_propagation();
                                this.choose_project_folders(window, cx)
                            })),
                    ),
            )
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            for (index, path) in dialog.folders.paths().iter().enumerate() {
                let group = SharedString::from(format!("project-folder-{index}"));
                let parent = path.parent().unwrap_or(path);
                let row = line()
                    .group(group.clone())
                    .child(chrome::icon_tile(Icon::new(IconName::Folder), cx))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_baseline()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .max_w(px(200.))
                                    .truncate()
                                    .font_medium()
                                    .text_color(colors.text_primary)
                                    .child(folder_name(path)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(colors.text_muted)
                                    .child(short_path(parent, home.as_deref())),
                            ),
                    )
                    // Which one is the main one only matters beside another.
                    .when(index == 0 && several, |this| {
                        this.child(chrome::pill(
                            rust_i18n::t!("project.add.folders.main").to_string(),
                            Tone::Quiet,
                            cx,
                        ))
                    })
                    .when(index > 0 && !editing, |this| {
                        this.child(
                            div()
                                .opacity(0.)
                                .group_hover(group, |this| this.opacity(1.))
                                .child(
                                    Button::new(("make-main-folder", index))
                                        .ghost()
                                        .xsmall()
                                        .label(
                                            rust_i18n::t!("project.add.folders.make_main")
                                                .to_string(),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            if let Some(dialog) = this.add_project.as_mut() {
                                                dialog.folders.make_main(index);
                                                this.project_sources_changed(window, cx);
                                            }
                                        })),
                                ),
                        )
                    })
                    // A project that exists keeps the folder it is keyed by.
                    .when(index > 0 || !editing, |this| {
                        this.child(
                            Button::new(("remove-folder", index))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Close).text_color(colors.text_muted))
                                .tooltip(rust_i18n::t!("project.add.folders.remove").to_string())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(dialog) = this.add_project.as_mut() {
                                        dialog.folders.remove(index);
                                        this.project_sources_changed(window, cx);
                                    }
                                })),
                        )
                    });
                rows.push(if index > 0 {
                    ruled(row).into_any_element()
                } else {
                    row.into_any_element()
                });
            }
            let empty = rows.is_empty();
            let hover = colors.row_hover();
            let ring = colors.accent.opacity(0.55);
            let add = if empty { line() } else { ruled(line()) };
            if let Some(field) = &dialog.typed {
                rows.push(
                    add.child(
                        div().flex_1().min_w_0().child(
                            Input::new(field)
                                .appearance(false)
                                .focus_bordered(false)
                                .disabled(dialog.busy)
                                .px_0()
                                .text_size(px(13.)),
                        ),
                    )
                    .child(
                        Button::new("add-typed-folder")
                            .ghost()
                            .xsmall()
                            .label(rust_i18n::t!("project.add.folders.add").to_string())
                            .disabled(dialog.typed_folder(cx).is_none())
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(dialog) = this.add_project.as_mut() {
                                    dialog.add_typed(window, cx);
                                    this.project_sources_changed(window, cx);
                                }
                            })),
                    )
                    .into_any_element(),
                );
            } else {
                rows.push(
                    // The box rounds its corners but does not clip to them.
                    add.id("choose-project-folders")
                        .rounded_b(px(tokens.radius.control))
                        .tab_index(0)
                        .focus_visible(move |this| this.bg(ring.opacity(0.2)))
                        .cursor_pointer()
                        .hover(move |this| this.bg(hover))
                        .text_color(colors.text_secondary)
                        .on_click(cx.listener(|this, _, window, cx| {
                            // Return in a field submits; here it opens the picker.
                            cx.stop_propagation();
                            this.choose_project_folders(window, cx)
                        }))
                        .child(
                            div()
                                .w(px(24.))
                                .flex()
                                .justify_center()
                                .child(Icon::new(IconName::Plus).with_size(px(14.))),
                        )
                        .child(rust_i18n::t!("project.add.folders.add").to_string())
                        .into_any_element(),
                );
            }
            v_flex().child(
                ginka_ui::field::boxed(false, cx).overflow_hidden().child(
                    v_flex()
                        .id("project-folders")
                        .max_h(px(246.))
                        .overflow_y_scroll()
                        .children(rows),
                ),
            )
        };

        let hint = (!cloning).then(|| {
            rust_i18n::t!(if several {
                "project.add.folders.hint.several"
            } else {
                "project.add.folders.hint"
            })
            .to_string()
        });
        let source_label = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                rust_i18n::t!(if cloning {
                    "project.add.url.label"
                } else {
                    "project.add.folders.label"
                })
                .to_string(),
            )
            .children((!bare).then(|| self.project_source_menu(cx)).flatten());
        Some(
            chrome::dialog_over(
                chrome::dialog("add-project-dialog", 480., cx)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        this.add_project_key(event, window, cx)
                    }))
                    .child(chrome::dialog_head(
                        rust_i18n::t!(if editing {
                            "project.add.title.edit"
                        } else {
                            "project.add.title"
                        })
                        .to_string(),
                        cx.listener(|this, _, _, cx| {
                            this.add_project = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(chrome::labelled(
                        rust_i18n::t!("project.add.name.label").to_string(),
                        ginka_ui::field::input(&dialog.name)
                            .in_dialog()
                            .leading(Icon::new(IconName::Folder))
                            .disabled(dialog.busy),
                        cx,
                    ))
                    .child(chrome::labelled(source_label, sources, cx))
                    .children(hint.map(|hint| chrome::dialog_note(hint, colors.text_muted)))
                    .children(
                        dialog
                            .error
                            .clone()
                            .map(|error| chrome::dialog_note(error, colors.status_error)),
                    )
                    .child(
                        chrome::dialog_foot().child(
                            Button::new("add-project-submit")
                                .primary()
                                .disabled(!ready)
                                .label(
                                    rust_i18n::t!(match (cloning, dialog.busy) {
                                        (true, true) => "project.add.url.working",
                                        (true, false) => "project.add.url.submit",
                                        _ if editing => "project.add.submit.edit",
                                        _ => "project.add.submit",
                                    })
                                    .to_string(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.submit_add_project(window, cx)
                                })),
                        ),
                    ),
                cx,
            )
            .into_any_element(),
        )
    }

    /// Where a new project's source comes from: folders that are here, or a
    /// repository to clone. A project that exists has its source.
    fn project_source_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self
            .add_project
            .as_ref()
            .filter(|dialog| dialog.editing.is_none())?;
        let folders = if self.local_paths {
            "project.add.from.here"
        } else {
            "project.add.from.there"
        };
        let cloning = dialog.cloning;
        let label = if cloning {
            "project.add.from.clone"
        } else {
            folders
        };
        let shell = cx.entity();
        Some(
            div()
                // Return here opens the menu; in the dialog it submits.
                .on_key_down(|event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "enter" {
                        cx.stop_propagation();
                    }
                })
                .child(
                    Button::new("project-source")
                        .ghost()
                        .compact()
                        .small()
                        .disabled(dialog.busy)
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_size(px(12.5))
                                .child(rust_i18n::t!(label).to_string())
                                .child(Icon::new(IconName::ChevronDown).with_size(px(13.))),
                        )
                        .dropdown_menu(move |menu, _, _| {
                            [(folders, false), ("project.add.from.clone", true)]
                                .into_iter()
                                .fold(menu, |menu, (label, clone)| {
                                    let shell = shell.clone();
                                    menu.item(
                                        PopupMenuItem::new(rust_i18n::t!(label).to_string())
                                            .checked(cloning == clone)
                                            .on_click(move |_, window, _| {
                                                // Once the menu has gone and given
                                                // the focus back.
                                                let shell = shell.clone();
                                                window.on_next_frame(move |window, cx| {
                                                    shell.update(cx, |this, cx| {
                                                        this.set_project_source(clone, window, cx)
                                                    })
                                                });
                                            }),
                                    )
                                })
                        }),
                )
                .into_any_element(),
        )
    }

    fn set_project_source(&mut self, clone: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.add_project.as_mut().filter(|dialog| !dialog.busy) else {
            return;
        };
        dialog.cloning = clone;
        dialog.error = None;
        let field = if clone { &dialog.url } else { &dialog.name };
        field.read(cx).focus_handle(cx).focus(window, cx);
        self.project_sources_changed(window, cx);
    }

    /// The setup dialog: what runs in a new worktree and which files come
    /// along, for one repository at a time.
    fn setup_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use ginka_ui::setup::Submit;
        let dialog = self.setup_dialog.as_ref()?;
        let form = &dialog.forms[dialog.at];
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        let submit = form.submit(cx);
        let field = |label: &str, state: &Entity<TextareaState>| {
            chrome::labelled(
                rust_i18n::t!(label).to_string(),
                ginka_ui::field::boxed(false, cx).py(px(4.)).child(
                    Textarea::new(state)
                        .appearance(false)
                        .disabled(dialog.busy || form.shown.problem.is_some())
                        .font_family(cx.theme_mono_font())
                        .text_size(px(12.5)),
                ),
                cx,
            )
        };
        let repositories = (dialog.forms.len() > 1).then(|| {
            h_flex().w_full().child(chrome::segmented(cx).children(
                dialog.forms.iter().enumerate().map(|(at, form)| {
                    chrome::segment(
                        ("setup-repository", at),
                        folder_name(&form.shown.folder),
                        at == dialog.at,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(dialog) =
                            this.setup_dialog.as_mut().filter(|dialog| !dialog.busy)
                        {
                            dialog.at = at;
                            dialog.error = None;
                            dialog.focus(window, cx);
                            cx.notify();
                        }
                    }))
                }),
            ))
        });
        Some(
            chrome::dialog_over(
                chrome::dialog("setup-dialog", 520., cx)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            this.setup_dialog = None;
                            cx.notify();
                        }
                    }))
                    .child(chrome::dialog_head(
                        rust_i18n::t!("setup.title").to_string(),
                        cx.listener(|this, _, _, cx| {
                            this.setup_dialog = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .children(repositories)
                    .when(
                        !form.shown.allowed && form.shown.problem.is_none(),
                        |this| {
                            this.child(chrome::dialog_note(
                                rust_i18n::t!("setup.ask").to_string(),
                                colors.text_primary,
                            ))
                        },
                    )
                    .child(field("setup.commands", &form.commands))
                    .child(field("setup.copy", &form.copy))
                    .child(chrome::dialog_note(
                        rust_i18n::t!("setup.hint").to_string(),
                        colors.text_muted,
                    ))
                    .children(
                        form.shown
                            .problem
                            .clone()
                            .or_else(|| dialog.error.clone())
                            .map(|error| chrome::dialog_note(error, colors.status_error)),
                    )
                    .child(
                        chrome::dialog_foot().child(
                            Button::new("setup-submit")
                                .primary()
                                .disabled(dialog.busy || submit == Submit::Nothing)
                                .label(
                                    rust_i18n::t!(match (submit, form.shown.waiting.is_empty()) {
                                        (Submit::Allow, true) => "setup.allow",
                                        (Submit::Allow, false) => "setup.allow.run",
                                        (_, false) => "setup.save.run",
                                        _ => "project.add.submit.edit",
                                    })
                                    .to_string(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.submit_setup(window, cx)
                                })),
                        ),
                    ),
                cx,
            )
            .into_any_element(),
        )
    }

    /// Ask for the API key a login is to run on.
    fn open_login_key(
        &mut self,
        account: ginka_protocol::AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("sk-…"));
        key.read(cx).focus_handle(cx).focus(window, cx);
        self.login_key = Some(LoginKey {
            replaces: self
                .accounts
                .iter()
                .any(|known| known.id == account && known.signed_in == Some(true)),
            account,
            key,
            error: None,
            busy: false,
        });
        cx.notify();
    }

    fn submit_login_key(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.login_key.as_mut().filter(|dialog| !dialog.busy) else {
            return;
        };
        dialog.busy = true;
        dialog.error = None;
        let key = ginka_protocol::model::ApiKey::new(dialog.key.read(cx).value().to_string());
        let account = dialog.account.clone();
        let replace = dialog.replaces;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = account.clone();
            let taken = cx
                .background_spawn(async move { link.set_account_key(&asked, key, replace).await })
                .await;
            this.update(cx, |this, cx| {
                // Closed in the meantime, or open for another login.
                let open = this
                    .login_key
                    .as_mut()
                    .filter(|dialog| dialog.account == account);
                match taken {
                    Ok(()) => {
                        if open.is_some() {
                            this.login_key = None;
                        }
                        let login = this.login_label(&account);
                        this.show_notice(
                            rust_i18n::t!("settings.logins.key.done", login = login).to_string(),
                            cx,
                        );
                    }
                    Err(message) => match open {
                        Some(dialog) => {
                            dialog.busy = false;
                            dialog.error = Some(message);
                        }
                        None => this.show_notice(message, cx),
                    },
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// What a login is called, or its id when it is not known here.
    fn login_label(&self, account: &ginka_protocol::AccountId) -> String {
        self.accounts
            .iter()
            .find(|known| &known.id == account)
            .map_or_else(|| account.0.clone(), |known| known.label.clone())
    }

    /// The API key dialog, drawn over the window like the palette.
    fn login_key_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.login_key.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let agent = self
            .accounts
            .iter()
            .find(|known| known.id == dialog.account)
            .and_then(|known| {
                let provider = known.provider.as_str();
                self.agents.iter().find(|agent| agent.id == provider)
            })
            .map_or_else(
                || dialog.account.0.clone(),
                |agent| agent.display_name.clone(),
            );
        let login = self.login_label(&dialog.account);
        Some(
            chrome::dialog_over(
                chrome::dialog("login-key", 460., cx)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                this.login_key = None;
                                cx.notify();
                            }
                            "enter" => this.submit_login_key(cx),
                            _ => {}
                        }
                    }))
                    .child(chrome::dialog_head(
                        rust_i18n::t!("settings.logins.key.title", login = login).to_string(),
                        cx.listener(|this, _, _, cx| {
                            this.login_key = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(
                        ginka_ui::field::input(&dialog.key)
                            .in_dialog()
                            .disabled(dialog.busy),
                    )
                    .child(chrome::dialog_note(
                        rust_i18n::t!("settings.logins.key.hint", agent = agent).to_string(),
                        tokens.colors().text_muted,
                    ))
                    .when(dialog.replaces, |this| {
                        this.child(chrome::dialog_note(
                            rust_i18n::t!("settings.logins.key.replaces").to_string(),
                            tokens.colors().text_primary,
                        ))
                    })
                    .children(
                        dialog
                            .error
                            .clone()
                            .map(|error| chrome::dialog_note(error, tokens.colors().status_error)),
                    )
                    .child(
                        chrome::dialog_foot().child(
                            Button::new("login-key-submit")
                                .primary()
                                .disabled(dialog.busy)
                                .label(
                                    if dialog.replaces {
                                        rust_i18n::t!("settings.logins.key.submit_replace")
                                    } else {
                                        rust_i18n::t!("settings.logins.key.submit")
                                    }
                                    .to_string(),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_login_key(cx)
                                })),
                        ),
                    ),
                cx,
            )
            .into_any_element(),
        )
    }

    /// The add-login dialog, drawn over the window like the palette.
    fn add_account_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.add_account.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let display = self
            .agents
            .iter()
            .find(|agent| agent.id == dialog.provider)
            .map(|agent| agent.display_name.clone())
            .unwrap_or_else(|| dialog.provider.clone());
        let busy = dialog.busy;

        Some(
            chrome::dialog_over(
                chrome::dialog("add-account", 460., cx)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        this.add_account_key(event, cx)
                    }))
                    .child(chrome::dialog_head(
                        rust_i18n::t!("composer.account.add.title", agent = display).to_string(),
                        cx.listener(|this, _, _, cx| {
                            this.add_account = None;
                            cx.notify();
                        }),
                        cx,
                    ))
                    .child(ginka_ui::field::input(&dialog.id).in_dialog())
                    .child(ginka_ui::field::input(&dialog.label).in_dialog())
                    .child(ginka_ui::field::input(&dialog.home).in_dialog())
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("composer.account.add.hint").to_string()),
                    )
                    .child(
                        Checkbox::new("add-account-share")
                            .checked(dialog.shared)
                            .label(rust_i18n::t!("composer.account.add.share").to_string())
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                if let Some(dialog) = this.add_account.as_mut() {
                                    dialog.shared = *checked;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(rust_i18n::t!("composer.account.add.share.hint").to_string()),
                    )
                    .children(dialog.error.clone().map(|error| {
                        div()
                            .text_xs()
                            .text_color(tokens.colors().status_error)
                            .child(error)
                    }))
                    .child(
                        chrome::dialog_foot().child(
                            Button::new("add-account-submit")
                                .primary()
                                .disabled(busy)
                                .label(rust_i18n::t!("composer.account.add.submit").to_string())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.submit_add_account(cx)
                                })),
                        ),
                    ),
                cx,
            )
            .into_any_element(),
        )
    }

    /// The model chip, when the chosen agent offers a choice of models.
    ///
    /// Absent rather than empty for an agent that decides its own model:
    /// Codex resolves it from the user's own configuration, and a picker
    /// showing nothing would suggest something was broken.
    fn model_chip_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let models = self.models();
        // An agent whose models are not known has none to choose from, but a
        // new conversation can still go to another agent.
        if models.is_empty()
            && !(self.starting_new_session()
                && !ginka_ui::models::available_providers(&self.agents).is_empty())
        {
            return None;
        }
        let selected = self
            .model_to_start()
            .and_then(|chosen| models.iter().find(|model| model.id == chosen));
        let label = selected
            .map(|model| model.label.clone())
            // A model the agent no longer lists is still the one that runs.
            .or_else(|| self.model_to_start())
            .unwrap_or_else(|| rust_i18n::t!("composer.model.default").to_string());
        let effort = self.model_options_to_start().0;
        let effort_label = selected
            .filter(|m| !m.reasoning_efforts.is_empty())
            .map(|model| effort_name(model, effort.as_deref()));
        let open = matches!(self.picker, Some(Picker::Model | Picker::ReasoningEffort));
        let logo = self.agent_to_start().map(|id| {
            let agent = ginka_ui::workspace::Agent::from_id(&id);
            (agent.logo(), agent.brand_color())
        });
        let effort_panel = (self.picker == Some(Picker::ReasoningEffort))
            .then(|| self.effort_panel(cx))
            .flatten()
            .map(row_flyout);
        let tokens = Tokens::global(cx);
        Some(
            div().relative().children(effort_panel).child(
                h_flex()
                    .id("model-chip")
                    .role(gpui::Role::Button)
                    .aria_label(
                        effort_label
                            .as_ref()
                            .map_or_else(|| label.clone(), |level| format!("{label} {level}")),
                    )
                    .track_focus(&self.model_focus)
                    .focus_visible(|style| style.bg(tokens.colors().row_active()))
                    .on_key_down(cx.listener(Self::model_key))
                    .h(px(28.))
                    .px(px(9.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .when(open, |this| this.bg(tokens.colors().row_active()))
                    .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                        this.picker_chip_hovered = *hovered;
                    }))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_model_controls(window, cx);
                    }))
                    .children(logo.map(|(logo, color)| {
                        logo.size(px(13.))
                            .text_color(color.unwrap_or(tokens.colors().text_secondary))
                    }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(tokens.colors().text_secondary)
                            .child(label),
                    )
                    .children(effort_label.map(|effort| {
                        div()
                            .text_size(px(11.))
                            .text_color(tokens.colors().text_muted)
                            .child(effort)
                    }))
                    .child(
                        Icon::new(if open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.))
                        .text_color(tokens.colors().text_muted),
                    ),
            ),
        )
    }

    /// Whether composer option changes can still affect the next session.
    fn starting_new_session(&self) -> bool {
        self.start_fresh
            || self
                .session
                .as_ref()
                .and_then(|row| row.session.as_ref())
                .is_none()
    }

    /// Open the compact panel only for a model that exposes effort levels.
    fn toggle_model_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.picker, Some(Picker::Model | Picker::ReasoningEffort)) {
            self.picker = None;
            self.composer.read(cx).focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let Some(model) = self
            .selected_model()
            .filter(|m| !m.reasoning_efforts.is_empty())
        else {
            return self.open_model_picker(window, cx);
        };
        let at =
            ginka_ui::models::effort_position(&model, self.model_options_to_start().0.as_deref());
        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(model.reasoning_efforts.len() as f32)
                .step(1.)
                .default_value(at as f32)
        });
        let changed = cx.subscribe_in(
            &slider,
            window,
            |this, _, event: &SliderEvent, window, cx| {
                if this.picker != Some(Picker::ReasoningEffort) {
                    return;
                }
                match event {
                    SliderEvent::Change(_) => cx.notify(),
                    SliderEvent::Release(value) => {
                        this.model_focus.focus(window, cx);
                        this.apply_effort(value.start() as usize, cx);
                    }
                }
            },
        );
        self.effort_slider = Some((slider, changed));
        self.picker = Some(Picker::ReasoningEffort);
        self.model_focus.focus(window, cx);
        cx.notify();
    }

    /// Preview during a drag, dispatch the complete options just once on release.
    fn apply_effort(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(model) = self.selected_model() else {
            return;
        };
        let effort = ginka_ui::models::effort_at(&model, at).map(str::to_owned);
        let (current, tier) = self.model_options_to_start();
        if current == effort {
            return;
        }
        if self.starting_new_session() {
            self.chosen_reasoning_effort = effort;
            self.chosen_service_tier = tier;
            self.remember_current_model_options();
        } else {
            self.update_existing_session_options(Some(model.id), effort, tier, cx);
        }
        cx.notify();
    }

    fn set_effort_stop(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((slider, _)) = &self.effort_slider {
            slider.update(cx, |state, cx| state.set_value(at as f32, window, cx));
            self.model_focus.focus(window, cx);
            self.apply_effort(at, cx);
        }
    }

    fn model_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if self.picker == Some(Picker::ReasoningEffort) {
            let Some((slider, _)) = &self.effort_slider else {
                return;
            };
            let at = slider.read(cx).value().start() as usize;
            let end = slider.read(cx).max_value() as usize;
            match key {
                "left" | "down" => self.set_effort_stop(at.saturating_sub(1), window, cx),
                "right" | "up" => self.set_effort_stop((at + 1).min(end), window, cx),
                "home" => self.set_effort_stop(0, window, cx),
                "end" => self.set_effort_stop(end, window, cx),
                "enter" => self.open_model_picker(window, cx),
                "escape" | "space" => self.toggle_model_controls(window, cx),
                _ => return,
            }
        } else if matches!(key, "enter" | "space") {
            self.toggle_model_controls(window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    fn effort_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let model = self.selected_model()?;
        let (slider, _) = self.effort_slider.as_ref()?;
        let at = slider.read(cx).value().start() as usize;
        let label = effort_name(&model, ginka_ui::models::effort_at(&model, at));
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        Some(
            v_flex()
                .w(px(264.))
                .p_3()
                .gap_1()
                .rounded(px(tokens.radius.surface))
                .bg(colors.menu_gradient())
                .border_1()
                .border_color(colors.border_strong)
                .shadow(colors.float_shadow())
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    if !this.picker_chip_hovered {
                        this.picker = None;
                        cx.notify();
                    }
                }))
                .child(
                    h_flex()
                        .items_center()
                        .child(div().w(px(26.)))
                        .child(
                            div()
                                .flex_1()
                                .text_center()
                                .text_size(px(14.))
                                .text_color(colors.text_primary)
                                .child(label),
                        )
                        .child(
                            Button::new("effort-reset")
                                .ghost()
                                .small()
                                .icon(IconName::Undo2)
                                .tooltip(
                                    rust_i18n::t!("composer.option.provider_default").to_string(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.set_effort_stop(0, window, cx)
                                })),
                        ),
                )
                .child(
                    h_flex()
                        .id("effort-model")
                        .justify_center()
                        .items_center()
                        .gap_1()
                        .rounded(px(tokens.radius.control))
                        .py_1()
                        .cursor_pointer()
                        .hover(|style| style.bg(tokens.colors().row_hover()))
                        .text_size(px(12.))
                        .text_color(colors.text_secondary)
                        .child(div().min_w_0().truncate().child(model.label))
                        .child(Icon::new(IconName::ChevronRight).size(px(12.)))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_model_picker(window, cx)),
                        ),
                )
                .child(effort_track(slider, cx))
                .into_any_element(),
        )
    }

    /// Service-tier chip when the selected model advertises a choice.
    fn service_tier_chip_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let model = self.selected_model()?;
        if model.service_tiers.is_empty() {
            return None;
        }
        let tokens = Tokens::global(cx);
        let label = self
            .model_options_to_start()
            .1
            .and_then(|chosen| {
                model
                    .service_tiers
                    .iter()
                    .find(|option| option.id == chosen)
                    .map(|option| option.label.clone())
            })
            .unwrap_or_else(|| rust_i18n::t!("composer.tier.default").to_string());
        Some(
            h_flex()
                .id("service-tier-chip")
                .role(gpui::Role::Button)
                .aria_label(label.clone())
                .focusable()
                .tab_stop(true)
                .focus_visible(|style| style.bg(tokens.colors().row_active()))
                .when(self.picker == Some(Picker::ServiceTier), |el| {
                    el.bg(tokens.colors().row_active())
                })
                .h(px(28.))
                .px(px(9.))
                .gap(px(6.))
                .items_center()
                .rounded(px(tokens.radius.control))
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_picker(Picker::ServiceTier, cx)))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(tokens.colors().text_secondary)
                        .child(label),
                )
                .child(
                    Icon::new(if self.picker == Some(Picker::ServiceTier) {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size(px(12.))
                    .text_color(tokens.colors().text_muted),
                ),
        )
    }

    /// Which agent the composer would start, and whether it can be.
    ///
    /// The readiness is the point. An agent that is missing or signed out used
    /// to be discoverable only by sending a prompt and reading the failure it
    /// produced; saying so here is the difference between a tool that works
    /// and one that appears not to.
    fn agent_chip(&self, cx: &App) -> impl IntoElement {
        let tokens = Tokens::global(cx);
        let chosen = self.agent_to_start();
        let status = chosen
            .as_ref()
            .and_then(|id| self.agents.iter().find(|agent| &agent.id == id));

        let (name, note, colour) = match (&chosen, status) {
            (None, _) => (
                rust_i18n::t!("composer.no_agent").to_string(),
                None,
                tokens.colors().text_muted,
            ),
            (Some(id), None) => (
                // Probed but unknown, or not probed yet.
                id.clone(),
                None,
                tokens.colors().text_secondary,
            ),
            (Some(_), Some(agent)) if !agent.installed => (
                agent.display_name.clone(),
                Some(rust_i18n::t!("composer.agent.missing").to_string()),
                tokens.colors().status_error,
            ),
            (Some(_), Some(agent)) if agent.authenticated == Some(false) => (
                agent.display_name.clone(),
                Some(rust_i18n::t!("composer.agent.signed_out").to_string()),
                tokens.colors().status_attention,
            ),
            (Some(_), Some(agent)) => (
                agent.display_name.clone(),
                None,
                tokens.colors().text_secondary,
            ),
        };

        h_flex()
            .h(px(28.))
            .px(px(9.))
            .gap(px(6.))
            .items_center()
            .rounded(px(tokens.radius.control))
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .children(
                self.session
                    .as_ref()
                    .map(|session| session.agent.glyph().size(px(14.)).text_color(colour)),
            )
            .child(div().text_size(px(12.)).text_color(colour).child(name))
            .children(note.map(|note| {
                div()
                    .text_size(px(12.))
                    .text_color(colour)
                    .child(format!("· {note}"))
            }))
    }

    /// The hairline strip under the composer: worktree left, branch right.
    /// Start the next prompt as a new conversation rather than a follow-up.
    ///
    /// Resuming is the right default — that is what a workspace's session is
    /// for — but a task that has nothing to do with the last one should not
    /// inherit its context, and the vendor charges for carrying it.
    fn new_session_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.session.as_ref()?.session.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        Some(
            h_flex()
                .id("new-session")
                .h(px(22.))
                .px(px(7.))
                .gap(px(5.))
                .items_center()
                .rounded(px(tokens.radius.control))
                .cursor_pointer()
                .when(self.start_fresh, |this| {
                    this.bg(tokens.colors().row_active())
                })
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.start_fresh = !this.start_fresh;
                    cx.notify();
                }))
                .child(
                    Icon::new(IconName::Plus)
                        .size(px(11.))
                        .text_color(tokens.colors().text_muted),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(if self.start_fresh {
                            tokens.colors().text_secondary
                        } else {
                            tokens.colors().text_muted
                        })
                        .child(rust_i18n::t!("composer.new_session").to_string()),
                ),
        )
    }

    /// The hairline strip under the composer: where this runs on the left,
    /// which branch on the right. `docs/ui.md` §3.3.
    ///
    /// The project is a chip rather than a label because it is a choice: it is
    /// how a chat is aimed at a project without going to the sidebar, and how
    /// a project is registered from the middle of the window where the reader
    /// already is.
    fn context_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::global(cx).clone();
        let new_session = self.new_session_button(cx);
        let label = self
            .project_label(cx)
            .unwrap_or_else(|| rust_i18n::t!("composer.context.project").to_string().into());
        let chosen = self.project_label(cx).is_some();
        let branch = self
            .session
            .as_ref()
            .map(|session| session.branch.clone())
            .filter(|branch| !branch.is_empty());
        let indexed = self.session.as_ref().map(|session| session.indexed);
        // In words while it starts and when it failed; the rest of the time a
        // mark in its state's colour, and the tooltip.
        let index_label = if self.index_starting {
            rust_i18n::t!("composer.index.starting").to_string()
        } else if self.index_error.is_some() {
            rust_i18n::t!("composer.index.failed").to_string()
        } else {
            String::new()
        };
        let index_colour = if self.index_error.is_some() {
            tokens.colors().status_error
        } else if indexed == Some(true) {
            tokens.colors().status_done
        } else {
            tokens.colors().text_muted
        };

        h_flex()
            .w_full()
            .px(px(6.))
            .gap_2()
            .flex_wrap()
            .justify_between()
            .items_center()
            .child(
                self.picker_host(
                    Picker::Project,
                    h_flex()
                        .id("project-chip")
                        .role(gpui::Role::Button)
                        .aria_label(label.clone())
                        .focusable()
                        .tab_stop(true)
                        .focus_visible(|style| style.bg(tokens.colors().row_active()))
                        .min_w_0()
                        .h(px(22.))
                        .px(px(6.))
                        .gap(px(5.))
                        .items_center()
                        .rounded(px(tokens.radius.control))
                        .cursor_pointer()
                        .when(self.picker == Some(Picker::Project), |this| {
                            this.bg(tokens.colors().row_active())
                        })
                        .hover(|this| this.bg(tokens.colors().row_hover()))
                        .tooltip(|window, cx| {
                            Tooltip::new(rust_i18n::t!("composer.project.pick").to_string())
                                .build(window, cx)
                        })
                        .on_click(
                            cx.listener(|this, _, _, cx| this.toggle_picker(Picker::Project, cx)),
                        )
                        .child(
                            Icon::new(IconName::Folder)
                                .size_3()
                                .text_color(tokens.colors().text_muted),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(if chosen {
                                    tokens.colors().text_secondary
                                } else {
                                    tokens.colors().text_muted
                                })
                                .truncate()
                                .child(label),
                        )
                        .child(
                            Icon::new(IconName::ChevronDown)
                                .size(px(11.))
                                .text_color(tokens.colors().text_muted),
                        ),
                    cx,
                ),
            )
            .children((self.workspace_sessions.len() > 1).then(|| {
                self.picker_host(
                    Picker::Conversation,
                    Button::new("conversation-chip")
                        .ghost()
                        .h(px(22.))
                        .px(px(6.))
                        .label(rust_i18n::t!("composer.conversation.pick").to_string())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_picker(Picker::Conversation, cx)
                        })),
                    cx,
                )
            }))
            // One unit, so it moves to a second line whole; there the branch
            // name is what gives way, rather than running under its neighbour.
            .child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .children(indexed.map(|ready| {
                        Button::new("workspace-index")
                            // The toolkit draws a button's hover itself; a second
                            // one trips its debug assertion.
                            .ghost()
                            .disabled(self.index_starting)
                            .h(px(22.))
                            .px(px(6.))
                            .rounded(px(tokens.radius.control))
                            .xsmall()
                            .text_color(index_colour)
                            .tooltip(self.index_error.clone().map_or_else(
                                || {
                                    if ready {
                                        rust_i18n::t!("palette.workspace.reindex").to_string()
                                    } else {
                                        rust_i18n::t!("palette.workspace.index").to_string()
                                    }
                                },
                                |error| {
                                    rust_i18n::t!("composer.index.error", error = error).to_string()
                                },
                            ))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.index_workspace(window, cx)),
                            )
                            .accessibility_label(
                                rust_i18n::t!(if ready {
                                    "composer.index.ready"
                                } else {
                                    "composer.index.action"
                                })
                                .to_string(),
                            )
                            .child(
                                h_flex()
                                    .gap(px(5.))
                                    .items_center()
                                    .child(
                                        Icon::empty()
                                            .path(ginka_ui::assets::icon::INDEX)
                                            .size(px(13.))
                                            .text_color(index_colour),
                                    )
                                    .when(!index_label.is_empty(), |this| {
                                        this.child(div().text_size(px(11.)).child(index_label))
                                    }),
                            )
                    }))
                    .children(branch.map(|branch| {
                        self.picker_host(
                            Picker::Branch,
                            h_flex()
                                .id("branch-chip")
                                .min_w_0()
                                .h(px(22.))
                                .px(px(6.))
                                .gap(px(5.))
                                .items_center()
                                .rounded(px(tokens.radius.control))
                                .when(self.picker == Some(Picker::Branch), |this| {
                                    this.bg(tokens.colors().row_active())
                                })
                                .cursor_pointer()
                                .hover(|this| this.bg(tokens.colors().row_hover()))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_branch_picker(window, cx)
                                }))
                                .child(
                                    Icon::empty()
                                        .path(ginka_ui::assets::icon::GIT_BRANCH)
                                        .size_3()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(11.))
                                        .text_color(tokens.colors().text_muted)
                                        .truncate()
                                        .child(branch),
                                )
                                .child(
                                    Icon::new(IconName::ChevronDown)
                                        .size(px(11.))
                                        .text_color(tokens.colors().text_muted),
                                ),
                            cx,
                        )
                    }))
                    .children(new_session),
            )
    }

    /// The terminal dock: a tab strip over the shell in front.
    ///
    /// One strip per workspace, because the shells are the workspace's: a
    /// build running in one worktree has nothing to do with the tab a reader
    /// has open in another.
    fn terminal_dock(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let active = self.terminals.active_index();
        let split = self.terminals.split_ids();
        let active_has_output = self
            .terminals
            .active()
            .is_some_and(|tab| !tab.screen.text().is_empty());
        let has_selection = self.quoteable_terminal_selection().is_some();
        let history_offset = self
            .terminals
            .active()
            .map(|tab| tab.screen.display_offset())
            .unwrap_or(0);

        v_flex()
            .size_full()
            // Docked, it is divided from the conversation above it; in the
            // panel the header above is its own.
            .when(!self.terminal_in_panel, |this| this.border_t_1())
            .border_color(tokens.colors().border_subtle)
            .bg(tokens.colors().bg_terminal)
            .child(
                h_flex()
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        h_flex()
                            .id("terminal-tabs")
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .overflow_x_scroll()
                            .children(self.terminals.tabs().iter().enumerate().map(
                                |(index, tab)| {
                                    let showing = index == active;
                                    let id = tab.id.clone();
                                    let closing = tab.id.clone();
                                    let confirming = self.terminals.close_confirmation(&tab.id);
                                    let show_label =
                                        rust_i18n::t!("terminal.show", title = tab.title.clone())
                                            .to_string();
                                    let close_label = if confirming {
                                        rust_i18n::t!("terminal.close.confirm").to_string()
                                    } else {
                                        rust_i18n::t!("terminal.close").to_string()
                                    };
                                    // Buttons inside, so the title and the
                                    // close are each reachable by keyboard;
                                    // the tab around them is the shared shape.
                                    chrome::tab(
                                        SharedString::from(format!("terminal-tab:{}", tab.id)),
                                        showing,
                                        cx,
                                    )
                                    .gap_0p5()
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "show-terminal:{id}"
                                        )))
                                        .text()
                                        .xsmall()
                                        .accessibility_label(show_label)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.show_terminal(index, window, cx)
                                        }))
                                        .child(
                                            h_flex()
                                                .gap(px(6.))
                                                .items_center()
                                                .child(chrome::tab_icon(
                                                    Icon::new(IconName::SquareTerminal),
                                                    showing,
                                                    cx,
                                                ))
                                                .child(
                                                    chrome::tab_label(tab.title.clone())
                                                        .text_size(px(12.5))
                                                        .text_color(if showing {
                                                            tokens.colors().text_primary
                                                        } else {
                                                            tokens.colors().text_secondary
                                                        }),
                                                ),
                                        ),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!(
                                            "close-terminal:{id}"
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .tooltip(close_label.clone())
                                        .accessibility_label(close_label)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.request_terminal_close(closing.clone(), cx)
                                        }))
                                        .child(
                                            if confirming {
                                                div()
                                                    .text_xs()
                                                    .text_color(tokens.colors().status_attention)
                                                    .child(
                                                        rust_i18n::t!("terminal.close.short")
                                                            .to_string(),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                Icon::new(IconName::Close)
                                                    .size(px(11.))
                                                    .text_color(tokens.colors().text_muted)
                                                    .into_any_element()
                                            },
                                        ),
                                    )
                                },
                            )),
                    )
                    .children(
                        (self.session.is_some()
                            && self.quick_commands.iter().any(|command| {
                                command.kind == ginka_protocol::model::QuickCommandKind::Shell
                            }))
                        .then(|| {
                            let label = rust_i18n::t!("terminal.quick").to_string();
                            Button::new("quick-commands")
                                .ghost()
                                .compact()
                                .small()
                                .tooltip(label.clone())
                                .accessibility_label(label)
                                .child(
                                    Icon::new(IconName::Play)
                                        .size_3()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.quick_menu_open = !this.quick_menu_open;
                                    cx.notify();
                                }))
                        }),
                    )
                    .children(self.session.is_some().then(|| {
                        let label = rust_i18n::t!("terminal.open").to_string();
                        Button::new("new-terminal")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(label.clone())
                            .accessibility_label(label)
                            .child(
                                Icon::new(IconName::Plus)
                                    .size_3()
                                    .text_color(tokens.colors().text_muted),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_terminal(window, cx)),
                            )
                    }))
                    .children(split.is_some().then(|| {
                        let label = rust_i18n::t!("terminal.split.focus_other").to_string();
                        Button::new("focus-other-terminal-pane")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(label.clone())
                            .accessibility_label(label.clone())
                            .label(label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_other_terminal_pane(window, cx)
                            }))
                    }))
                    .children((!self.terminals.is_empty()).then(|| {
                        let label = if split.is_some() {
                            rust_i18n::t!("terminal.split.close").to_string()
                        } else {
                            rust_i18n::t!("terminal.split.open").to_string()
                        };
                        Button::new("split-terminal")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(label.clone())
                            .accessibility_label(label)
                            .label(if split.is_some() {
                                rust_i18n::t!("terminal.split.close.short").to_string()
                            } else {
                                rust_i18n::t!("terminal.split.open.short").to_string()
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_terminal_split(window, cx)
                            }))
                    }))
                    .children((!self.terminals.is_empty()).then(|| {
                        Button::new("find-terminal")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(rust_i18n::t!("terminal.search.open").to_string())
                            .child(Icon::new(IconName::Search).size_3())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_terminal_search(window, cx)
                            }))
                    }))
                    .children(active_has_output.then(|| {
                        let label = rust_i18n::t!("terminal.copy_output").to_string();
                        Button::new("copy-terminal-output")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(label.clone())
                            .accessibility_label(label)
                            .child(Icon::new(IconName::Copy).size_3())
                            .on_click(cx.listener(|this, _, _, cx| this.copy_terminal_output(cx)))
                    }))
                    .children(has_selection.then(|| {
                        let label = rust_i18n::t!("terminal.quote_selection").to_string();
                        Button::new("quote-terminal-selection")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(label.clone())
                            .accessibility_label(label.clone())
                            .label(rust_i18n::t!("terminal.quote_selection.short").to_string())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quote_terminal_selection(window, cx)
                            }))
                    }))
                    .children((history_offset > 0).then(|| {
                        Button::new("terminal-live")
                            .ghost()
                            .compact()
                            .small()
                            .tooltip(rust_i18n::t!("terminal.history.live.tooltip").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.terminal_to_live(cx)))
                            .child(
                                rust_i18n::t!(
                                    "terminal.history.lines_back",
                                    count = history_offset
                                )
                                .to_string(),
                            )
                    })),
            )
            .children(self.quick_menu(cx))
            .children(self.terminal_search_bar(cx))
            .child(self.terminal_panes(cx))
    }

    /// One terminal viewport, or the two panes of an active split.
    fn terminal_panes(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        if let Some(split) = self.terminals.split_ids() {
            let active = self.terminals.active_id();
            return h_flex()
                .flex_1()
                .min_w_0()
                .children(split.into_iter().enumerate().filter_map(|(index, id)| {
                    let tab = self.terminals.tabs().iter().find(|tab| tab.id == id)?;
                    Some(
                        v_flex()
                            .id(SharedString::from(format!("terminal-pane:{id}")))
                            .flex_1()
                            .min_w_0()
                            .when(active.as_ref() == Some(&id), |this| {
                                this.border_t_1().border_color(tokens.colors().accent)
                            })
                            .when(index > 0, |this| {
                                this.border_l_1()
                                    .border_color(tokens.colors().border_subtle)
                            })
                            .child(self.terminal_screen(&id, &tab.screen, cx)),
                    )
                }))
                .into_any_element();
        }
        match self.terminals.active() {
            Some(tab) => self
                .terminal_screen(&tab.id, &tab.screen, cx)
                .into_any_element(),
            None => self.terminal_start(cx).into_any_element(),
        }
    }

    /// Find controls for the terminal in front.
    fn terminal_search_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let search = self.terminal_search.as_ref()?;
        if self.terminals.active_id().as_ref() != Some(&search.terminal) {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let count = search
            .chosen
            .map(|chosen| format!("{} / {}", chosen + 1, search.matches.len()))
            .unwrap_or_else(|| format!("0 / {}", search.matches.len()));
        Some(
            h_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(tokens.colors().border_subtle)
                .bg(tokens.colors().bg_surface)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_terminal_search(window, cx);
                    }
                }))
                .child(div().flex_1().child(ginka_ui::field::input(&search.query)))
                .child(
                    div()
                        .min_w(px(58.))
                        .text_xs()
                        .text_color(tokens.colors().text_muted)
                        .child(count),
                )
                .child(
                    Button::new("previous-terminal-match")
                        .ghost()
                        .disabled(search.matches.is_empty())
                        .tooltip(rust_i18n::t!("transcript.search.previous").to_string())
                        .child(Icon::new(IconName::ArrowUp).size_3())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_terminal_search(ginka_ui::search::Direction::Previous, cx)
                        })),
                )
                .child(
                    Button::new("next-terminal-match")
                        .ghost()
                        .disabled(search.matches.is_empty())
                        .tooltip(rust_i18n::t!("transcript.search.next").to_string())
                        .child(Icon::new(IconName::ArrowDown).size_3())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.step_terminal_search(ginka_ui::search::Direction::Next, cx)
                        })),
                )
                .child(
                    Button::new("close-terminal-search")
                        .ghost()
                        .tooltip(rust_i18n::t!("transcript.search.close").to_string())
                        .child(Icon::new(IconName::Close).size_3())
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_terminal_search(window, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    /// What the dock says before there is a shell in it.
    fn terminal_start(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        v_flex().flex_1().items_center().justify_center().child(
            div()
                .id("open-terminal")
                .px_3()
                .py_1p5()
                .rounded(px(tokens.radius.control))
                .bg(tokens.colors().bg_surface)
                .border_1()
                .border_color(tokens.colors().border_subtle)
                .text_sm()
                .text_color(tokens.colors().text_secondary)
                .cursor_pointer()
                .hover(|this| this.bg(tokens.colors().row_hover()))
                .on_click(cx.listener(|this, _, window, cx| this.open_terminal(window, cx)))
                .child(rust_i18n::t!("terminal.open").to_string()),
        )
    }

    /// The shell's screen, cell by cell.
    ///
    /// Every cell is drawn, blanks included: a shell that painted a bar across
    /// the width would otherwise lose its right-hand end, and a background
    /// colour would stop wherever the text did.
    fn terminal_screen(
        &self,
        terminal: &ginka_protocol::TerminalId,
        screen: &ginka_ui::terminal::TerminalScreen,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let mono = cx.theme_mono_font();
        let cell_width = px(self.terminal_cell);
        let selected = self.terminal_search.as_ref().and_then(|search| {
            (search.terminal == *terminal)
                .then(|| search.chosen.and_then(|chosen| search.matches.get(chosen)))
                .flatten()
        });
        let rows = screen.rows_of_cells_with_match(selected);
        let selection = self
            .terminal_selection
            .as_ref()
            .filter(|drag| drag.terminal == *terminal)
            .map(|drag| drag.selection);
        let worktree = self.session.as_ref().map(|row| row.path.clone());
        let others = self.session.as_ref().map(other_roots).unwrap_or_default();
        let active = self.terminals.active_id().as_ref() == Some(terminal);
        let focus_terminal = terminal.clone();
        let drag_terminal = terminal.clone();
        let bounds_terminal = terminal.clone();
        let shell = cx.entity();
        let scroll_terminal = terminal.clone();
        let terminal_key = terminal.clone();

        v_flex()
            .id(SharedString::from(format!("terminal-screen:{terminal}")))
            .flex_1()
            .min_w_0()
            .px(px(TERMINAL_PADDING))
            .py_1()
            .overflow_hidden()
            .font_family(mono)
            .text_size(px(TERMINAL_TEXT))
            .line_height(px(TERMINAL_LINE_HEIGHT))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.begin_terminal_selection(&focus_terminal, event.position, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                this.extend_terminal_selection(&drag_terminal, event, cx)
            }))
            .on_prepaint(move |bounds, _, cx| {
                shell.update(cx, |this, _| {
                    this.terminal_bounds.insert(bounds_terminal.clone(), bounds);
                });
            })
            .on_scroll_wheel(cx.listener(move |this, event: &ScrollWheelEvent, _, cx| {
                this.scroll_terminal(&scroll_terminal, event, cx)
            }))
            .when(active, |this| {
                this.track_focus(&self.terminal_focus)
                    .key_context("Terminal")
                    .on_action(cx.listener(Self::paste_into_terminal))
                    .on_action(cx.listener(Self::on_copy_terminal_output))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                        this.type_into_terminal(event, cx)
                    }))
            })
            .children(rows.into_iter().enumerate().map(|(row_index, row)| {
                let text = row.iter().map(|cell| cell.text).collect::<String>();
                let links = worktree
                    .as_deref()
                    .map(|root| ginka_ui::terminal::file_links(&text, root, &others))
                    .unwrap_or_default();
                let mut elements = Vec::new();
                let mut column = 0;
                while column < row.len() {
                    if let Some(link) = links.iter().find(|link| link.columns.start == column) {
                        let end = link.columns.end.min(row.len());
                        let path = link.path.clone();
                        let click_link = link.clone();
                        let location = match (link.line, link.column) {
                            (Some(line), Some(column)) => {
                                format!("{}:{line}:{column}", link.path)
                            }
                            (Some(line), None) => format!("{}:{line}", link.path),
                            _ => link.path.clone(),
                        };
                        let label =
                            rust_i18n::t!("terminal.open_file", location = location).to_string();
                        elements.push(
                            Button::new(SharedString::from(format!(
                                "terminal-file:{terminal_key}:{row_index}:{column}"
                            )))
                            .text()
                            .h(px(TERMINAL_LINE_HEIGHT))
                            .p_0()
                            .accessibility_label(label)
                            .child(
                                h_flex()
                                    .group(TERMINAL_LINK)
                                    .text_size(px(TERMINAL_TEXT))
                                    .children(row[column..end].iter().cloned().enumerate().map(
                                        |(offset, cell)| {
                                            terminal_cell(
                                                cell,
                                                cell_width,
                                                &tokens,
                                                true,
                                                selection.is_some_and(|selection| {
                                                    selection.contains(
                                                        ginka_ui::terminal::TerminalPoint::new(
                                                            row_index,
                                                            column + offset,
                                                        ),
                                                    )
                                                }),
                                            )
                                        },
                                    )),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(range) = click_link.selection_range() {
                                    this.open_file_at(path.clone(), range, window, cx);
                                } else {
                                    this.open_file(path.clone(), window, cx);
                                }
                            }))
                            .into_any_element(),
                        );
                        column = end;
                    } else {
                        elements.push(terminal_cell(
                            row[column].clone(),
                            cell_width,
                            &tokens,
                            false,
                            selection.is_some_and(|selection| {
                                selection.contains(ginka_ui::terminal::TerminalPoint::new(
                                    row_index, column,
                                ))
                            }),
                        ));
                        column += 1;
                    }
                }
                h_flex().children(elements)
            }))
    }

    fn center(&self, selected_text: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        // The terminals are drawn in one place at a time: in the right panel
        // while its Terminal tab is on screen, in the dock otherwise.
        let now = std::time::Instant::now();
        let dock_open = (self.layout.is_open(Panel::TerminalDock)
            || self.panel_motion.closing(&Panel::TerminalDock, now))
            && !self.terminal_in_panel;
        let dock_motion = self.panel_motion.current(&Panel::TerminalDock, now);
        let dock_height = self.layout.size(Panel::TerminalDock);

        v_flex().size_full().child(
            // Named by its row count, like the columns: a group that gains a
            // row shares its height out again, and the dock came back shorter
            // than it was left.
            v_resizable(SharedString::from(format!(
                "centre-rows:{}",
                1 + usize::from(dock_open)
            )))
            .on_resize({
                let this = cx.entity();
                let slots = self.layout.rows();
                move |state, _, cx| {
                    let slots = slots.clone();
                    let state = state.clone();
                    this.update(cx, |this, cx| this.record_resize(slots, &state, cx));
                }
            })
            .child(resizable_panel().child(match self.compare_view(cx) {
                Some(compare) => compare,
                None => {
                    // An empty column is the ordinary way this window
                    // opens, so it is a front door with the composer at
                    // its centre rather than a blank over a foot-bar.
                    let conversation = if self.shows_home() {
                        self.home(cx)
                    } else {
                        v_flex()
                            .size_full()
                            .child(self.transcript(selected_text, cx))
                            .children(self.question_form_view(cx))
                            .child(self.composer(cx))
                            .into_any_element()
                    };
                    self.attachment_drop_target(conversation, cx)
                }
            }))
            .when(dock_open, |this| {
                this.child(
                    resizable_panel()
                        .size(dock_height)
                        .size_range(px(120.)..px(560.))
                        .child(panel_entrance(
                            div()
                                .relative()
                                .size_full()
                                .child(self.terminal_dock(cx))
                                .child({
                                    let shell = cx.entity().downgrade();
                                    canvas(
                                        move |bounds, _, cx| {
                                            shell
                                                .update(cx, |shell, cx| {
                                                    shell.terminal_dock_measured(bounds.size, cx)
                                                })
                                                .ok();
                                        },
                                        |_, _, _, _| {},
                                    )
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full()
                                }),
                            dock_motion,
                            0.0,
                        )),
                )
            }),
        )
    }
}

/// What a terminal's colour looks like in this theme.
///
/// The eight ANSI colours and their bright halves are resolved against the
/// theme's own palette rather than to fixed hexes: a terminal that hardcoded
/// them would clash with every theme but the one it was written against. What
/// a program asks for exactly — a truecolour escape — is given exactly.
fn terminal_colour(colour: ginka_ui::terminal::TerminalColor, tokens: &Tokens) -> Hsla {
    use ginka_ui::terminal::TerminalColor;
    let colors = tokens.colors();
    match colour {
        TerminalColor::Rgb(red, green, blue) => {
            gpui::rgb(((red as u32) << 16) | ((green as u32) << 8) | blue as u32).into()
        }
        TerminalColor::Named(index) => match index % 8 {
            0 => colors.text_muted,
            1 => colors.status_error,
            2 => colors.status_done,
            3 => colors.status_attention,
            4 => colors.accent,
            5 => colors.status_working,
            6 => colors.text_secondary,
            _ => colors.text_primary,
        },
    }
}

/// Draw one terminal cell without giving the view ownership of terminal state.
fn terminal_cell(
    cell: ginka_ui::terminal::ScreenCell,
    width: Pixels,
    tokens: &Tokens,
    linked: bool,
    selected: bool,
) -> AnyElement {
    div()
        // The grid's own width, whatever the glyph's: a fallback face or a
        // wide character would otherwise move everything after it.
        .w(width)
        .flex_shrink_0()
        .whitespace_nowrap()
        .when(cell.search_match, |this| {
            this.bg(tokens.colors().accent.opacity(0.35))
        })
        .when(cell.cursor, |this| {
            this.bg(tokens.colors().text_primary)
                .text_color(tokens.colors().bg_terminal)
        })
        .when(!cell.cursor, |this| {
            this.text_color(
                cell.foreground
                    .map(|colour| terminal_colour(colour, tokens))
                    .unwrap_or(tokens.colors().text_primary),
            )
            .when_some(cell.background, |this, colour| {
                this.bg(terminal_colour(colour, tokens))
            })
            // A path keeps the colour the program gave it, and is a link once
            // the pointer is on it: most lines of a build name a file.
            .when(linked, |this| {
                this.group_hover(TERMINAL_LINK, |this| {
                    this.text_color(tokens.colors().accent).underline()
                })
            })
        })
        .when(cell.bold, |this| this.font_semibold())
        .when(cell.italic, |this| this.italic())
        .when(cell.underline, |this| this.underline())
        .when(selected && !cell.cursor, |this| {
            this.bg(tokens.colors().accent.opacity(0.45))
        })
        .child(if cell.text == ' ' {
            // A space with no width is a hole in a painted bar.
            SharedString::from("\u{00a0}")
        } else {
            SharedString::from(cell.text.to_string())
        })
        .into_any_element()
}

/// Where a workspace's other repositories are.
fn other_roots(row: &ginka_ui::workspace::SessionRow) -> Vec<std::path::PathBuf> {
    row.repositories
        .iter()
        .map(|known| known.path.clone())
        .collect()
}

/// Re-read the workspaces and hand back the selected session, if any.
///
/// `Err` means the window has gone, which is how both loops know to stop.
async fn pull_rows(
    this: &WeakEntity<Shell>,
    link: &Arc<DaemonLink>,
    cx: &mut AsyncApp,
) -> Result<Option<SessionId>, ()> {
    let listing = link.clone();
    // A request to the daemon, which does the storage and one `git status` per
    // worktree: off the main thread, or the window stalls on every refresh.
    let (showing, target, wants_changes, wants_usage, usage_models, wants_history, context_lines) =
        this.update(cx, |this, cx| {
            let surfaces = this.surfaces.read(cx);
            let git = surfaces.shows(ginka_ui::surface::Surface::Git);
            (
                this.session.as_ref().map(|row| row.workspace.clone()),
                this.repository_target(cx),
                // Only while the surface that shows them is on screen: reading
                // a diff runs git over the whole worktree, and a panel nobody
                // is looking at is not worth that on every tick.
                git,
                surfaces.shows(ginka_ui::surface::Surface::Reports),
                surfaces.usage_models(),
                git && surfaces.history_is_open(),
                surfaces.diff_context(),
            )
        })
        .map_err(|_| ())?;
    let requested_workspace = showing.clone();
    let requested_target = target.clone();
    let (
        rows,
        projects,
        agents,
        provider_settings,
        accounts,
        plans,
        usage,
        checkpoints,
        target_checkpoints,
        workspace_sessions,
        changes,
        staged_changes,
        comments,
        history,
    ) = cx
        .background_spawn(async move {
            let rows = listing.workspaces(crate::daemon::now()).await;
            // Separately from the workspaces: a project with no worktree is
            // still a heading a chat can be started under.
            let projects = listing.projects().await;
            // Cached by the daemon, so this is a request rather than two
            // subprocesses per agent every tick.
            let agents = listing.agents().await;
            let provider_settings = listing.provider_settings().await;
            // The logins and their gauges: cached and pushed by the daemon
            // respectively, so both are a request rather than a probe.
            let accounts = listing.accounts().await;
            let plans = listing.plans().await;
            let usage = if wants_usage {
                listing.usage(30, usage_models).await
            } else {
                None
            };
            let checkpoints = match &showing {
                Some(workspace) => listing.checkpoints(workspace).await,
                None => Vec::new(),
            };
            let target_checkpoints = match &target {
                Some(target) if target.repository().is_some() => listing.checkpoints(target).await,
                _ => checkpoints.clone(),
            };
            let workspace_sessions = match &showing {
                Some(workspace) => listing.sessions(workspace.clone()).await,
                None => Vec::new(),
            };
            let (changes, staged_changes, comments) = match (&target, wants_changes) {
                (Some(workspace), true) => (
                    listing
                        .changes_with_context(
                            workspace,
                            ginka_protocol::ChangeSource::Unstaged,
                            context_lines,
                        )
                        .await,
                    listing
                        .changes_with_context(
                            workspace,
                            ginka_protocol::ChangeSource::Staged,
                            context_lines,
                        )
                        .await,
                    listing.comments(workspace).await,
                ),
                _ => (None, None, Vec::new()),
            };
            let history = match (&target, wants_history) {
                (Some(workspace), true) => listing.history(workspace, 50).await,
                _ => Vec::new(),
            };
            (
                rows,
                projects,
                agents,
                provider_settings,
                accounts,
                plans,
                usage,
                checkpoints,
                target_checkpoints,
                workspace_sessions,
                changes,
                staged_changes,
                comments,
                history,
            )
        })
        .await;
    // A machine that went to sleep answers with nothing, which is not the same
    // as having nothing: keep what was there, and say why it is not moving.
    if link.host().is_some() && !link.is_connected() {
        let trouble = link.trouble();
        return this
            .update(cx, |this, cx| {
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.set_trouble(trouble, cx));
                this.session.as_ref().and_then(|row| row.session.clone())
            })
            .map_err(|_| ());
    }
    tracing::debug!(
        rows = rows.len(),
        agents = agents.len(),
        "refreshed workspaces"
    );
    this.update(cx, |this, cx| {
        this.agents = agents;
        this.provider_settings = provider_settings;
        this.accounts = accounts;
        this.plans = plans;
        this.checkpoints = checkpoints;
        if this.session.as_ref().map(|row| &row.workspace) == requested_workspace.as_ref() {
            this.workspace_sessions = workspace_sessions;
        }
        // Turned to another repository since, it has been read for already.
        let still_shown = this.repository_target(cx) == requested_target;
        if still_shown {
            this.surfaces.update(cx, |surfaces, cx| {
                surfaces.set_checkpoints(target_checkpoints, cx)
            });
        }
        let has_worktree = this.session.is_some();
        this.surfaces.update(cx, |surfaces, cx| {
            surfaces.set_has_worktree(has_worktree, cx)
        });
        if let Some(usage) = usage {
            this.surfaces
                .update(cx, |surfaces, cx| surfaces.set_usage(usage, cx));
        }
        let trouble = this.link.trouble();
        this.projects = projects.iter().map(ProjectRow::from_project).collect();
        let listed = this.projects.clone();
        this.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_projects(listed, cx);
            sidebar.set_trouble(trouble, cx);
        });
        if wants_changes && still_shown {
            this.surfaces.update(cx, |surfaces, cx| {
                if surfaces.diff_context() != context_lines {
                    return;
                }
                let staged = staged_changes
                    .as_ref()
                    .map(|changes| changes.files.iter().map(|file| file.path.clone()).collect())
                    .unwrap_or_default();
                surfaces.set_changes(changes, cx);
                surfaces.set_staged_changes(staged_changes, cx);
                surfaces.set_staged(staged, cx);
                surfaces.set_comments(comments, cx);
                surfaces.set_history(history, cx);
            });
        }
        if !this.is_popout() {
            crate::dock::set_badge(ginka_ui::notify::badge(
                rows.iter().filter(|row| !row.archived).map(|row| row.state),
            ));
        }
        // The first time there are rows to choose from, open where the
        // window was left (`ginka_ui::tabs::restore_selection`).
        let restore = (!this.selection_restored && !rows.is_empty())
            .then(|| {
                this.selection_restored = true;
                let live: Vec<_> = rows
                    .iter()
                    .filter(|row| !row.archived)
                    .map(|row| row.workspace.clone())
                    .collect();
                ginka_ui::tabs::restore_selection(
                    this.settings.last_workspace.as_deref(),
                    &this.tabs.workspaces(),
                    &live,
                )
            })
            .flatten();
        this.sidebar
            .update(cx, |sidebar, cx| sidebar.set_rows(rows, cx));
        if let Some(workspace) = restore
            && this.sidebar.read(cx).selected_row().is_none()
        {
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.select_workspace(&workspace, cx));
        }
        // The saved commands follow the project on screen, on the same tick.
        this.refresh_quick_commands(cx);
        this.refresh_setups(cx);
        this.refresh_cron_jobs(cx);
        this.close_if_gone(cx);
        match this.sidebar.read(cx).selected_row().cloned() {
            Some(mut row) => {
                // The row a window opens on arrives here rather than through a
                // selection, so its own arrangement is put back here; without
                // it, the first switch away would save the bare defaults over
                // it.
                let arrived =
                    this.session.as_ref().map(|shown| &shown.workspace) != Some(&row.workspace);
                if arrived {
                    this.remember_workspace_view(cx);
                    this.workspace_sessions.clear();
                }
                this.target_project = Some(ProjectName(row.origin.to_string()));
                let workspace = row.workspace.clone();
                if !arrived
                    && let Some(selected) = this
                        .session
                        .as_ref()
                        .and_then(|shown| shown.session.as_ref())
                    && let Some(session) = this
                        .workspace_sessions
                        .iter()
                        .find(|session| &session.id == selected)
                {
                    row.select_session(session);
                }
                // The conversation on screen was moved or deleted from
                // elsewhere, and the workspace has no other to show.
                let shown = this.session.as_ref().and_then(|row| row.session.as_ref());
                if !arrived
                    && row.session.is_none()
                    && shown.is_some()
                    && shown == this.transcript_of.as_ref()
                {
                    this.forget_transcript();
                }
                this.session = Some(row);
                if arrived {
                    this.restore_workspace_view(&workspace, cx);
                    this.load_restored_surfaces(cx);
                }
            }
            // Nothing selected is the home screen, which is where a window
            // opens and where "new chat" leaves it.
            None if this.sidebar.read(cx).selection().is_none() => {
                this.session = None;
                this.workspace_sessions.clear();
            }
            // Selected but not listed yet: a workspace this window has just
            // made, which the next refresh will name.
            None => {}
        }
        this.show_pending_conversation(cx);
        cx.notify();
        this.session.as_ref().and_then(|row| row.session.clone())
    })
    .map_err(|_| ())
}

/// Fold in whatever the session has said since this window last looked.
async fn pull_transcript(
    this: &WeakEntity<Shell>,
    link: &Arc<DaemonLink>,
    session: SessionId,
    cx: &mut AsyncApp,
) -> Result<(), ()> {
    let after = this
        .update(cx, |this, _| this.transcript_cursor(&session))
        .map_err(|_| ())?;
    let reading = link.clone();
    let asked = session.clone();
    let entries = cx
        .background_spawn(async move {
            // Opening: the latest page, not the whole history — once what
            // was said in the vendor's own CLI meanwhile is part of it.
            if after == 0 {
                reading.sync_cli_session(&asked).await;
                reading.transcript_tail(&asked, None, TRANSCRIPT_PAGE).await
            } else {
                reading.transcript(&asked, after).await
            }
        })
        .await;
    this.update(cx, |this, cx| {
        // The reader may have moved on while this was being read; folding it
        // in would put one conversation's words under another's name.
        if this.session.as_ref().and_then(|row| row.session.as_ref()) == Some(&session) {
            this.fold(&session, &entries, cx);
        }
    })
    .map_err(|_| ())
}

/// Re-read one workspace's open tickets after a push or navigation.
async fn pull_tickets(
    this: &WeakEntity<Shell>,
    link: &Arc<DaemonLink>,
    workspace: WorkspaceId,
    cx: &mut AsyncApp,
) -> Result<(), ()> {
    let listing = link.clone();
    let requested = workspace.clone();
    let tickets = cx
        .background_spawn(async move { listing.tickets(&requested).await })
        .await;
    this.update(cx, |this, cx| {
        if this.session.as_ref().map(|row| &row.workspace) == Some(&workspace) {
            this.tickets = tickets;
            cx.notify();
        }
    })
    .map_err(|_| ())
}

/// Re-read one session's ordered follow-up queue after a push or navigation.
async fn pull_queue(
    this: &WeakEntity<Shell>,
    link: &Arc<DaemonLink>,
    session: SessionId,
    cx: &mut AsyncApp,
) -> Result<(), ()> {
    let listing = link.clone();
    let requested = session.clone();
    let (messages, can_send_now, paused, resume_at) = cx
        .background_spawn(async move { listing.queued_messages(&requested).await })
        .await;
    this.update(cx, |this, cx| {
        if this.session.as_ref().and_then(|row| row.session.as_ref()) == Some(&session) {
            this.queued_messages = messages;
            this.queue_can_send_now = can_send_now;
            this.queue_paused = paused;
            this.queue_resume_at = resume_at;
            this.queue_error = None;
            cx.notify();
        }
    })
    .map_err(|_| ())
}

/// The mono family is a theme concern, not a per-view constant.
trait MonoFont {
    fn theme_mono_font(&self) -> SharedString;
}

impl MonoFont for App {
    fn theme_mono_font(&self) -> SharedString {
        gpui_component::Theme::global(self).mono_font_family.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let in_panel = self
            .surfaces
            .read(cx)
            .shows(ginka_ui::surface::Surface::Terminal)
            && self.layout.is_open(Panel::RightPanel);
        if in_panel != self.terminal_in_panel {
            self.terminal_in_panel = in_panel;
            self.resize_terminal(cx);
        }
        // Before anything is measured: the tail on screen is whatever the
        // reveal has walked out so far.
        self.write_a_little_more(window);
        self.sync_question_form(window, cx);
        self.sync_placeholder(window, cx);
        self.sync_window_title(window);
        if let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) {
            // Whether the branch has an open pull request whose checks the
            // Git surface can offer to fix.
            let repositories = self
                .session
                .as_ref()
                .map(|row| row.repositories.clone())
                .unwrap_or_default();
            let own_dirty = self.session.as_ref().is_some_and(|row| row.status.dirty);
            let target = self.repository_target(cx);
            let other = repositories
                .iter()
                .find(|known| Some(&known.id) == target.as_ref())
                .cloned();
            let open_pull_request = self.session.as_ref().is_some_and(|row| {
                let pull_request = match &other {
                    Some(other) => &other.pull_request,
                    None => &row.pull_request,
                };
                pull_request.as_ref().is_some_and(|pull_request| {
                    matches!(
                        pull_request.state,
                        ginka_protocol::model::PullRequestState::Open
                            | ginka_protocol::model::PullRequestState::Draft
                    )
                })
            });
            let watch = self
                .session
                .as_ref()
                .filter(|_| other.is_none())
                .and_then(|row| row.pull_request_watch.clone());
            let unpublished = other.is_none()
                && workspace.parts().is_some_and(|(name, _)| {
                    self.projects
                        .iter()
                        .any(|project| project.name == name && project.unpublished)
                });
            let stack = self
                .session
                .as_ref()
                .filter(|_| other.is_none())
                .and_then(|row| ginka_ui::stack::line(row, self.sidebar.read(cx).rows()));
            self.surfaces.update(cx, |surfaces, cx| {
                surfaces.set_workspace(workspace, window, cx);
                surfaces.set_stack(stack);
                surfaces.set_repositories(repositories, own_dirty, cx);
                surfaces.set_open_pull_request(open_pull_request);
                surfaces.set_pull_request_watch(watch);
                surfaces.set_unpublished(unpublished);
            });
        }
        // Copied out: the headers below bind listeners through `cx`, and a
        // borrow of the theme held across that is a borrow held across the
        // whole window.
        let tokens = Tokens::global(cx).clone();
        let place = self.sidebar.read(cx).place();
        let in_workspace = place == crate::sidebar::Place::Workspace;
        // Only a project can do without the rail: the other places have
        // nothing else on screen to get back from.
        let now = std::time::Instant::now();
        self.panel_motion.prune(now);
        let shown =
            |panel: Panel| self.layout.is_open(panel) || self.panel_motion.closing(&panel, now);
        let sidebar_open = shown(Panel::Sidebar) || !in_workspace;
        let right_open = shown(Panel::RightPanel) && in_workspace;
        let sidebar_motion = self.panel_motion.current(&Panel::Sidebar, now);
        let right_motion = self.panel_motion.current(&Panel::RightPanel, now);
        // The toolkit's columns share a new window width out in proportion,
        // which would widen the sidebar with the window. A group that starts
        // over takes the widths it is given instead.
        let window_width = window.viewport_size().width;
        let (sidebar_width, right_width) =
            self.layout
                .side_widths(window_width, sidebar_open, right_open);
        let columns = (window_width, sidebar_open, right_open);
        if self.columns_for != Some(columns) {
            self.columns_for = Some(columns);
            self.columns = cx.new(|_| ResizableState::default());
        }
        // Only a workspace has a right panel to fill the window with.
        let maximized = self.surfaces_maximized && right_open;
        // Built before the column chain: both headers bind listeners, and the
        // chain's own closures hold `self` while they run.
        // The sidebar keeps a header's height free for this strip.
        let window_controls = sidebar_open.then(|| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .child(self.window_controls(window, cx))
                .into_any_element()
        });
        let main: AnyElement = match place {
            crate::sidebar::Place::Workspace => {
                let column_header = self.column_header(window, cx).into_any_element();
                let selected_text = TextSelection::selected_text(window, cx);
                let selected_text =
                    ginka_ui::transcript::selected_quote(&selected_text).map(str::to_owned);
                let centre = self.center(selected_text, cx).into_any_element();
                v_flex()
                    .size_full()
                    .child(column_header)
                    // What the header leaves, and free to shrink to it. The
                    // resizable rows inside remember their last height, so as
                    // a plain full-height child the centre would refuse to
                    // get shorter than that, and a window made shorter would
                    // push the composer out by the header's height.
                    .child(div().flex_1().min_h_0().w_full().child(centre))
                    .into_any_element()
            }
            crate::sidebar::Place::Notes => self.notes.clone().into_any_element(),
            crate::sidebar::Place::Settings => self.settings_page(window, cx).into_any_element(),
            crate::sidebar::Place::Inbox => self.inbox_view(cx),
            crate::sidebar::Place::Board => self.agents_board(cx),
        };
        let slots: Vec<Option<Panel>> = self
            .layout
            .columns()
            .into_iter()
            .filter(|slot| match slot {
                Some(Panel::RightPanel) => right_open,
                Some(Panel::Sidebar) => sidebar_open,
                _ => true,
            })
            .collect();

        v_flex()
            .key_context(CONTEXT)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && this.picker.is_some() {
                    this.picker = None;
                    this.composer.read(cx).focus_handle(cx).focus(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            // An element of no size rather than the root itself: a root that
            // held the focus would take it from the composer at every press.
            .child(div().absolute().track_focus(&self.resting_focus))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_conversation_alone))
            .on_action(cx.listener(Self::on_pop_out))
            .on_action(cx.listener(Self::on_toggle_right_panel))
            .on_action(cx.listener(Self::on_toggle_terminal_dock))
            .on_action(cx.listener(Self::on_toggle_palette))
            .on_action(cx.listener(Self::on_search_everywhere))
            .on_action(cx.listener(Self::on_find_transcript))
            .on_action(cx.listener(Self::on_next_surface))
            .on_action(cx.listener(Self::on_previous_surface))
            .on_action(cx.listener(Self::on_next_terminal_tab))
            .on_action(cx.listener(Self::on_previous_terminal_tab))
            .on_action(cx.listener(Self::on_navigate_back))
            .on_action(cx.listener(Self::on_navigate_forward))
            .on_action(cx.listener(Self::on_switch_session))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_close_tab))
            .on_action(cx.listener(Self::on_close_all_tabs))
            .on_action(cx.listener(Self::on_open_board))
            .on_action(cx.listener(Self::on_next_session))
            .on_action(cx.listener(Self::on_previous_session))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_previous_tab))
            .size_full()
            // No background here: `Root` already paints the translucent window
            // and painting it again composites the alpha away.
            .text_color(tokens.colors().text_primary)
            .child(
                self.window_body(cx)
                    .when(maximized, |this| {
                        this.child(
                            div()
                                .flex_1()
                                .w_full()
                                .overflow_hidden()
                                .child(self.surfaces.clone()),
                        )
                    })
                    .when(!maximized, |this| {
                        this.child(
                            div().flex_1().w_full().overflow_hidden().child(
                                h_resizable("shell-columns")
                                    .with_state(&self.columns)
                                    .on_resize({
                                        let this = cx.entity();
                                        let slots = slots.clone();
                                        move |state, _, cx| {
                                            let slots = slots.clone();
                                            let state = state.clone();
                                            this.update(cx, |this, cx| {
                                                this.record_resize(slots, &state, cx)
                                            });
                                        }
                                    })
                                    .when(sidebar_open, |this| {
                                        this.child(
                                            resizable_panel()
                                                .size(sidebar_width)
                                                .size_range(SIDEBAR_RANGE)
                                                .child(
                                                    // The column runs to the top of the
                                                    // window and carries the window's own
                                                    // controls in its top strip, over
                                                    // its own background.
                                                    panel_entrance(
                                                        div()
                                                            .relative()
                                                            .size_full()
                                                            .child(self.sidebar.clone())
                                                            .children(window_controls),
                                                        sidebar_motion,
                                                        -1.0,
                                                    ),
                                                ),
                                        )
                                    })
                                    // The conversation keeps a readable measure: the
                                    // panels either side give way before it does, and
                                    // what is left over is clipped rather than drawn
                                    // under them.
                                    .child(
                                        resizable_panel()
                                            .size_range(CENTRE_MIN_WIDTH..Pixels::MAX)
                                            .child(
                                                div()
                                                    .size_full()
                                                    .overflow_hidden()
                                                    // Every place shares the same opaque base.
                                                    .bg(tokens.colors().reading())
                                                    .child(main),
                                            ),
                                    )
                                    .when(right_open, |this| {
                                        this.child(
                                            resizable_panel()
                                                .size(right_width)
                                                .size_range(RIGHT_PANEL_RANGE)
                                                .child(panel_entrance(
                                                    div().size_full().child(self.surfaces.clone()),
                                                    right_motion,
                                                    1.0,
                                                )),
                                        )
                                    }),
                            ),
                        )
                    }),
            )
            .children(self.notice_view(cx))
            .children(
                self.everywhere_view(cx)
                    .map(|view| overlay_fade("everywhere", view)),
            )
            .children(
                self.resume_view(cx)
                    .map(|view| overlay_fade("resume", view)),
            )
            .children(
                self.import_view(cx)
                    .map(|view| overlay_fade("import", view)),
            )
            .children(
                self.palette_view(cx)
                    .map(|view| overlay_fade("palette", view)),
            )
            .children(
                self.image_markup_view(cx)
                    .map(|view| overlay_fade("image-markup", view)),
            )
            .children(
                self.add_project_view(cx)
                    .or_else(|| self.setup_view(cx))
                    .map(|view| overlay_fade("add-project", view)),
            )
            .children(
                self.add_account_view(cx)
                    .map(|view| overlay_fade("add-account", view)),
            )
            .children(
                self.login_key_view(cx)
                    .map(|view| overlay_fade("login-key", view)),
            )
    }
}

impl Shell {
    /// The palette itself: a box over the window with what matches under it.
    ///
    /// Over everything rather than in a column: it is the one control that is
    /// about the window rather than about what is in it.
    fn palette_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let found = self.palette_entries(cx);
        let chosen = palette.chosen;
        let untyped = palette.typed.trim().is_empty();

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .id("palette")
                        .mt(px(120.))
                        .w(px(560.))
                        .max_h(px(420.))
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            this.palette_key(event, window, cx)
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .pl(px(14.))
                                .pr_2()
                                .py_2()
                                .border_b_1()
                                .border_color(tokens.colors().border_subtle)
                                // The palette is the field: a box inside it
                                // would be a second frame around one thing.
                                .child(
                                    Icon::new(IconName::Search)
                                        .size(px(15.))
                                        .flex_shrink_0()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&palette.query).appearance(false)),
                                ),
                        )
                        .child(
                            v_flex()
                                .id("palette-entries")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&palette.scroll)
                                .p(px(6.))
                                .children(found.iter().enumerate().map(|(index, entry)| {
                                    let command = entry.command.clone();
                                    // Headings only over the whole list: what
                                    // matches a word is in order of how well.
                                    let group = entry.command.group();
                                    let heading = (untyped
                                        && (index == 0
                                            || found[index - 1].command.group() != group))
                                        .then(|| {
                                            div()
                                                .px_2p5()
                                                .pt(px(if index == 0 { 4. } else { 12. }))
                                                .pb_1()
                                                .text_size(px(11.))
                                                .text_color(tokens.colors().text_muted)
                                                .child(rust_i18n::t!(group.label_key()).to_string())
                                        });
                                    let row = h_flex()
                                        .id(SharedString::from(format!("palette:{}", entry.id)))
                                        .w_full()
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded(px(tokens.radius.control))
                                        .gap_2()
                                        .items_center()
                                        .when(index == chosen, |this| {
                                            this.bg(tokens.colors().row_active())
                                        })
                                        .cursor_pointer()
                                        .hover(|this| this.bg(tokens.colors().row_hover()))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let selected_text = this
                                                .palette
                                                .as_ref()
                                                .and_then(|palette| palette.selected_text.clone());
                                            this.close_palette(window, cx);
                                            this.run_command(
                                                command.clone(),
                                                selected_text.as_deref(),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(
                                            palette_icon(&entry.command)
                                                .size(px(14.))
                                                .flex_shrink_0()
                                                .text_color(tokens.colors().text_muted),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_sm()
                                                .text_color(tokens.colors().text_primary)
                                                .truncate()
                                                .child(entry.label.clone()),
                                        )
                                        .children(
                                            entry
                                                .hint
                                                .clone()
                                                .map(|hint| chrome::key_cap(hint, cx)),
                                        );
                                    v_flex()
                                        .w_full()
                                        .flex_shrink_0()
                                        .children(heading)
                                        .child(row)
                                }))
                                .children(found.is_empty().then(|| {
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(rust_i18n::t!("palette.empty").to_string())
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// The mark before a line of the palette: what it acts on, so the eye can skip
/// to the right run without reading every line.
fn palette_icon(command: &ginka_ui::palette::Command) -> Icon {
    use ginka_ui::palette::{Command, Group};
    let path = |path: &'static str| Icon::empty().path(path);
    match command {
        Command::ShowSurface(surface) => surface.icon(),
        Command::TogglePanel(Panel::Sidebar) => Icon::new(IconName::PanelLeft),
        Command::TogglePanel(Panel::RightPanel) => Icon::new(IconName::PanelRight),
        Command::TogglePanel(Panel::TerminalDock) => Icon::new(IconName::PanelBottom),
        Command::SearchEverywhere | Command::FindTranscript | Command::FindTerminal => {
            Icon::new(IconName::Search)
        }
        Command::ToggleAppearance => Icon::new(IconName::Sun),
        Command::ShowSteps(_) => Icon::new(IconName::Eye),
        Command::ConversationAlone => Icon::new(IconName::Maximize),
        Command::PopOut => Icon::new(IconName::ExternalLink),
        Command::OpenHost(_) => Icon::new(IconName::Globe),
        Command::AttachFiles => path(ginka_ui::assets::icon::PAPERCLIP),
        Command::CopyConversationLink | Command::CopyPromptLink(_) => {
            Icon::new(IconName::ExternalLink)
        }
        Command::CopyTerminalOutput | Command::CopyTerminalContext | Command::CopyCliCommand => {
            Icon::new(IconName::Copy)
        }
        Command::QuoteTerminalSelection | Command::QuoteTranscriptSelection => {
            path(ginka_ui::assets::icon::QUOTE)
        }
        Command::NavigateBack | Command::PreviousSession => Icon::new(IconName::ArrowLeft),
        Command::NavigateForward | Command::NextSession => Icon::new(IconName::ArrowRight),
        Command::OpenInCli | Command::ResumeFromCli => Icon::new(IconName::SquareTerminal),
        other => match other.group() {
            Group::Window => Icon::new(IconName::LayoutDashboard),
            Group::Workspace => path(ginka_ui::assets::icon::GIT_BRANCH),
            Group::Quick => Icon::new(IconName::Play),
            Group::Terminal => Icon::new(IconName::SquareTerminal),
            Group::Project => Icon::new(IconName::Folder),
            Group::Conversations => Icon::new(IconName::ArrowRight),
        },
    }
}

/// The add-login dialog's own state while it is open.
struct AddAccount {
    /// The driver id the login is for.
    provider: String,
    id: Entity<InputState>,
    label: Entity<InputState>,
    /// A directory that already holds the login, if the reader has one.
    home: Entity<InputState>,
    /// Whether it sees the provider's other conversations.
    shared: bool,
    /// What the daemon said when it refused, shown until the next attempt.
    error: Option<String>,
    /// Set while the daemon is being asked, so Return twice is one request.
    busy: bool,
}

/// The dialog that gives a login an API key, while it is open. The key is in
/// its field and nowhere else, and goes with it.
struct LoginKey {
    account: ginka_protocol::AccountId,
    key: Entity<InputState>,
    /// The login is signed in, which the key takes the place of.
    replaces: bool,
    /// What the daemon said when it refused, shown until the next attempt.
    error: Option<String>,
    /// Set while the daemon is being asked.
    busy: bool,
}

/// The setup dialog's state while it is open.
struct SetupDialog {
    /// Whose setup it is.
    project: ProjectName,
    /// One for each of its repositories; never empty.
    forms: Vec<SetupForm>,
    /// The one on show.
    at: usize,
    /// What the daemon refused.
    error: Option<String>,
    /// Set while the daemon is being asked.
    busy: bool,
}

/// One repository's setup, with an entry on each line of a field.
struct SetupForm {
    /// The file as the fields were filled from it.
    shown: ginka_protocol::model::FolderSetup,
    commands: Entity<TextareaState>,
    copy: Entity<TextareaState>,
    /// Redraw as the fields change what submitting does.
    _changed: [Subscription; 2],
}

impl SetupForm {
    fn submit(&self, cx: &App) -> ginka_ui::setup::Submit {
        ginka_ui::setup::submit(
            &self.shown,
            &self.copy.read(cx).value(),
            &self.commands.read(cx).value(),
        )
    }
}

impl SetupDialog {
    fn new(
        project: ProjectName,
        setups: Vec<ginka_protocol::model::FolderSetup>,
        folder: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Shell>,
    ) -> Self {
        let at = folder
            .and_then(|folder| setups.iter().position(|setup| setup.folder == folder))
            .unwrap_or_default();
        let forms = setups
            .into_iter()
            .map(|shown| {
                let mut field = |text: String, hint: &str, rows| {
                    cx.new(|cx| {
                        TextareaState::new(window, cx)
                            .placeholder(rust_i18n::t!("setup.example", text = hint).to_string())
                            .auto_grow(rows, 10)
                            .default_value(text)
                    })
                };
                let commands = field(shown.commands.join("\n"), "pnpm install", 3);
                let copy = field(shown.copy.join("\n"), ".env", 2);
                let changed = [&commands, &copy].map(|field| {
                    cx.subscribe(field, |_, _, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            cx.notify();
                        }
                    })
                });
                SetupForm {
                    shown,
                    commands,
                    copy,
                    _changed: changed,
                }
            })
            .collect();
        Self {
            project,
            forms,
            at,
            error: None,
            busy: false,
        }
    }

    fn focus(&self, window: &mut Window, cx: &mut Context<Shell>) {
        let commands = self.forms[self.at].commands.clone();
        commands.update(cx, |field, cx| field.focus(window, cx));
    }
}

/// The project dialog's state while it is open.
struct AddProject {
    /// The project being edited; none while one is being added.
    editing: Option<ProjectRow>,
    /// Clone a repository rather than use folders that are here.
    cloning: bool,
    /// Reader-facing name stored separately from the stable path-derived key.
    name: Entity<InputState>,
    /// The repository to clone.
    url: Entity<InputState>,
    /// Where the clone goes; Ginka's own directory when nothing is chosen.
    into: Option<PathBuf>,
    /// The project's folders, its own one first.
    folders: ProjectFolders,
    /// Where a folder is typed, for a daemon on another machine: this one's
    /// picker cannot see the folders there.
    typed: Option<Entity<InputState>>,
    /// What validation or the daemon refused.
    error: Option<String>,
    /// Set while the daemon is being asked, so Return twice is one request.
    busy: bool,
    /// Redraw as the fields change what can be submitted.
    _changed: Vec<Subscription>,
}

impl AddProject {
    fn new(local_paths: bool, window: &mut Window, cx: &mut Context<Shell>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let typed = (!local_paths).then(|| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(rust_i18n::t!("project.add.source.typed").to_string())
            })
        });
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("project.add.url.placeholder").to_string())
        });
        let changed = [Some(&name), Some(&url), typed.as_ref()]
            .into_iter()
            .flatten()
            .map(|field| {
                cx.subscribe_in(field, window, |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.project_sources_changed(window, cx);
                    }
                })
            })
            .collect();
        let first = typed.as_ref().unwrap_or(&name);
        first.read(cx).focus_handle(cx).focus(window, cx);
        Self {
            editing: None,
            cloning: false,
            name,
            url,
            into: None,
            folders: ProjectFolders::default(),
            typed,
            error: None,
            busy: false,
            _changed: changed,
        }
    }

    /// Show what `row` has now.
    fn edit(&mut self, row: &ProjectRow) {
        self.folders = ProjectFolders::of(PathBuf::from(row.path.to_string()), row.folders.clone());
        self.editing = Some(row.clone());
    }

    /// The folder typed and not added yet.
    fn typed_folder(&self, cx: &App) -> Option<PathBuf> {
        let typed = self.typed.as_ref()?.read(cx).value().trim().to_string();
        (!typed.is_empty()).then(|| PathBuf::from(typed))
    }

    /// Add the typed folder to the others, and empty its field.
    fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Shell>) {
        if let Some(folder) = self.typed_folder(cx) {
            self.folders.add([folder]);
        }
        if let Some(typed) = &self.typed {
            typed.update(cx, |typed, cx| typed.set_value("", window, cx));
        }
    }

    /// What the project is called when no name is typed.
    fn default_name(&self, cx: &App) -> String {
        if let Some(row) = &self.editing {
            return row.name.0.clone();
        }
        let from = if self.cloning {
            ginka_core::clone::folder_for(&self.url.read(cx).value()).ok()
        } else {
            let typed = self.typed_folder(cx);
            self.folders
                .main()
                .or(typed.as_ref())
                .map(|path| folder_name(path))
        };
        from.unwrap_or_else(|| rust_i18n::t!("project.add.name.optional").to_string())
    }
}

/// The palette's own state while it is open.
struct Palette {
    query: Entity<InputState>,
    /// What has been typed, kept here so the filter is not a read of the input
    /// on every frame.
    typed: String,
    /// Which entry Return would run.
    chosen: usize,
    /// Where the list is, so that the keys keep what they choose on screen.
    scroll: ScrollHandle,
    /// Text selected before the palette took focus, retained for quote actions.
    selected_text: Option<String>,
    /// What had the focus before the palette took it.
    returns_to: Option<FocusHandle>,
}

/// What the access chip and its rows call a mode.
/// A picker card floating from the chip that opened it.
///
/// Pinned to the chip's top-left corner and opening upward: the composer sits
/// at the foot of the window, and a list that opened down would open off it.
fn chip_flyout(card: AnyElement) -> Div {
    div().absolute().top_0().left_0().child(
        deferred(
            anchored()
                .anchor(Anchor::BottomLeft)
                .offset(point(px(0.), px(-6.)))
                .snap_to_window_with_margin(px(8.))
                .child(ginka_ui::motion::fade_in("chip-flyout", div().child(card))),
        )
        .with_priority(1),
    )
}

/// A picker card floating from the trailing end of the composer's chip row.
///
/// For a picker whose choices change the chips themselves: a chip moves as
/// the labels in the row change width, and would take its card along.
fn row_flyout(card: AnyElement) -> Div {
    div().absolute().top_0().right_0().child(
        deferred(
            anchored()
                .anchor(Anchor::BottomRight)
                .offset(point(px(0.), px(-6.)))
                .snap_to_window_with_margin(px(8.))
                .child(ginka_ui::motion::fade_in("row-flyout", div().child(card))),
        )
        .with_priority(1),
    )
}

/// The mark each access mode is drawn with: an eye for looking only, a
/// closed lock for asking first, an open one for asking nothing, and a
/// warning where nothing holds the agent back.
fn access_icon(mode: ginka_protocol::AccessMode) -> Icon {
    match mode {
        ginka_protocol::AccessMode::ReadOnly => Icon::new(IconName::Eye),
        ginka_protocol::AccessMode::Ask => Icon::empty().path(ginka_ui::assets::icon::LOCK),
        ginka_protocol::AccessMode::Auto => Icon::empty().path(ginka_ui::assets::icon::LOCK_OPEN),
        ginka_protocol::AccessMode::Full => Icon::new(IconName::TriangleAlert),
    }
}

/// Full access is coloured wherever it is named: it stays chosen from one
/// conversation to the next, and must not be forgotten while it is.
fn access_colour(mode: ginka_protocol::AccessMode, otherwise: Hsla, tokens: &Tokens) -> Hsla {
    match mode {
        ginka_protocol::AccessMode::Full => tokens.colors().status_attention,
        _ => otherwise,
    }
}

fn access_label(mode: ginka_protocol::AccessMode) -> String {
    match mode {
        ginka_protocol::AccessMode::ReadOnly => rust_i18n::t!("composer.access.read_only"),
        ginka_protocol::AccessMode::Ask => rust_i18n::t!("composer.access.ask"),
        ginka_protocol::AccessMode::Auto => rust_i18n::t!("composer.access.auto"),
        ginka_protocol::AccessMode::Full => rust_i18n::t!("composer.access.full"),
    }
    .to_string()
}

/// What a mode lets the agent do, in a row's note.
fn access_note(mode: ginka_protocol::AccessMode) -> String {
    match mode {
        ginka_protocol::AccessMode::ReadOnly => rust_i18n::t!("composer.access.read_only.note"),
        ginka_protocol::AccessMode::Ask => rust_i18n::t!("composer.access.ask.note"),
        ginka_protocol::AccessMode::Auto => rust_i18n::t!("composer.access.auto.note"),
        ginka_protocol::AccessMode::Full => rust_i18n::t!("composer.access.full.note"),
    }
    .to_string()
}

/// Install a theme for Ginka and, when it is built in, for the GitHub client:
/// both read the same palette (`docs/ui.md` §2), from two globals of two
/// types, and one following the system while the other did not would be two
/// windows in one.
impl Shell {
    /// Whether the terminals are drawn anywhere: in the dock, or in the right
    /// panel's Terminal tab.
    fn terminal_on_screen(&self, cx: &App) -> bool {
        self.layout.is_open(Panel::TerminalDock)
            || (self.layout.is_open(Panel::RightPanel)
                && self
                    .surfaces
                    .read(cx)
                    .shows(ginka_ui::surface::Surface::Terminal))
    }

    /// Bring the terminals on screen: they already are when the right panel
    /// shows them, and otherwise the dock opens.
    fn bring_terminals_on_screen(&mut self, cx: &mut Context<Self>) {
        if !self.terminal_on_screen(cx) {
            self.toggle(Panel::TerminalDock, cx);
        }
    }

    /// The Terminal tab came on screen or left it: find the workspace's
    /// shells for it, and lay them out for wherever they are drawn now.
    fn follow_terminal_placement(&mut self, cx: &mut Context<Self>) {
        let in_panel = self.layout.is_open(Panel::RightPanel)
            && self
                .surfaces
                .read(cx)
                .shows(ginka_ui::surface::Surface::Terminal);
        if in_panel != self.terminal_in_panel {
            self.terminal_in_panel = in_panel;
            self.resize_terminal(cx);
        }
        if in_panel && self.terminals.is_empty() {
            self.adopt_terminals(cx);
        }
        cx.notify();
    }

    /// The right panel's terminal area was laid out at this size.
    fn terminal_area_measured(&mut self, size: Size<Pixels>, cx: &mut Context<Self>) {
        self.terminal_cell = terminal_cell_width(cx);
        let area = (f32::from(size.width), f32::from(size.height));
        if self.terminal_area != Some(area) {
            self.terminal_area = Some(area);
            if self.terminal_in_panel {
                self.resize_terminal(cx);
            }
        }
    }

    /// The terminal dock was laid out at this size.
    fn terminal_dock_measured(&mut self, size: Size<Pixels>, cx: &mut Context<Self>) {
        self.terminal_cell = terminal_cell_width(cx);
        let area = (f32::from(size.width), f32::from(size.height));
        if self.terminal_dock_area != Some(area) {
            self.terminal_dock_area = Some(area);
            if !self.terminal_in_panel {
                self.resize_terminal(cx);
            }
        }
    }

    /// Choose the theme, remember the choice, and repaint with it.
    fn set_appearance(
        &mut self,
        appearance: settings::Appearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_settings(move |settings| settings.appearance = appearance, cx);
        sync_native_appearance(appearance, cx);
        apply_theme(ginka_ui::Mode::resolve(appearance, window.appearance()), cx);
        window.refresh();
    }

    /// Show this much of a turn that is still going, from now on.
    fn show_steps(&mut self, steps: settings::Steps, cx: &mut Context<Self>) {
        self.change_settings(move |settings| settings.steps = steps, cx);
    }

    /// Leave only the conversation in the window, or bring back the panels
    /// that were put away for it.
    fn toggle_conversation_alone(&mut self, cx: &mut Context<Self>) {
        let (put_away, turned) = self.layout.alone(&self.put_away);
        self.put_away = put_away;
        for panel in turned {
            self.toggle(panel, cx);
        }
    }

    /// Switch to the other theme from the one on screen.
    fn toggle_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = ginka_ui::theme::toggled(self.settings.appearance, window.appearance());
        self.set_appearance(next, window, cx);
    }
}

// The native glass and controls must use the same palette as the GPUI
// content. Clear the override when returning to system appearance.
fn sync_native_appearance(choice: settings::Appearance, cx: &App) {
    cx.set_window_appearance(match choice {
        settings::Appearance::System => None,
        settings::Appearance::Light => Some(gpui::WindowAppearance::Light),
        settings::Appearance::Dark => Some(gpui::WindowAppearance::Dark),
    });
}

fn apply_theme(mode: ginka_ui::Mode, cx: &mut App) {
    ginka_ui::theme::apply(mode, cx);
    #[cfg(feature = "github")]
    e1_ui::Tokens::install(
        match mode {
            ginka_ui::Mode::Dark => e1_ui::Mode::Dark,
            ginka_ui::Mode::Light => e1_ui::Mode::Light,
        },
        cx,
    );
}

/// What the Git surface asks of the workspace's remote.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteAction {
    Pull,
    Push,
    PushWithLease,
    Sync,
}

impl Shell {
    /// Keep a transcript selection as a note in the project it came from.
    fn save_selection_as_note(&mut self, text: &str, cx: &mut Context<Self>) {
        let source = self.session.as_ref().map(|row| row.title.to_string());
        let (title, body) = ginka_ui::notes::from_selection(text, source.as_deref());
        let project = self
            .session
            .as_ref()
            .map(|row| ProjectName(row.origin.to_string()))
            .or_else(|| self.target_project.clone());
        let link = self.link.clone();
        let notes = self.notes.clone();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(
                    async move { link.save_note(None, project, title, body, None).await },
                )
                .await;
            this.update(cx, |this, cx| {
                if saved.is_some() {
                    notes.update(cx, |notes, cx| notes.reload(cx));
                    this.show_notice(rust_i18n::t!("transcript.note_saved").to_string(), cx);
                } else {
                    this.show_notice(rust_i18n::t!("transcript.note_failed").to_string(), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// An agent asked for something to be done in a workspace's browser: do it
    /// here if this window has one, and ask the user the first time.
    fn browser_asked(
        &mut self,
        ask: String,
        workspace: WorkspaceId,
        action: ginka_protocol::model::BrowserAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.sidebar.read(cx).holds().here(&workspace) {
            return;
        }
        let Some(needs_leave) = self.surfaces.update(cx, |surfaces, cx| {
            surfaces.browser_for_agent(&action, &workspace, window, cx)
        }) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (claim, asked) = (link.clone(), ask.clone());
            if !cx
                .background_spawn(async move { claim.take_browser_ask(&asked).await })
                .await
            {
                return;
            }
            let Ok(acting) = this.update(cx, |this, cx| {
                if needs_leave {
                    this.show_browser_request(&workspace, cx);
                }
                this.surfaces.update(cx, |surfaces, cx| {
                    surfaces.use_browser(&workspace, action, cx)
                })
            }) else {
                return;
            };
            let outcome = acting.await;
            cx.background_spawn(async move { link.answer_browser_ask(ask, outcome).await })
                .await;
        })
        .detach();
    }

    /// Put the question whether an agent may use the browser where the user
    /// will see it: in the browser when its workspace is on screen, and
    /// otherwise as a word about which workspace asks.
    fn show_browser_request(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
        let here = self
            .session
            .as_ref()
            .is_some_and(|row| row.workspace == *workspace);
        if here {
            if !self.layout.is_open(Panel::RightPanel) {
                self.toggle(Panel::RightPanel, cx);
            }
            self.surfaces.update(cx, |surfaces, cx| {
                surfaces.show(ginka_ui::surface::Surface::Browser, cx)
            });
        } else {
            let text = rust_i18n::t!(
                "surface.browser.agent.elsewhere",
                workspace = workspace.0.as_str()
            );
            self.show_notice(text.to_string(), cx);
        }
    }

    /// Say something short at the foot of the window, for a moment.
    fn show_notice(&mut self, text: String, cx: &mut Context<Self>) {
        let id = self.notice.as_ref().map_or(1, |(_, id)| id + 1);
        self.notice = Some((text.into(), id));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_FOR).await;
            this.update(cx, |this, cx| {
                if this.notice.as_ref().is_some_and(|(_, shown)| *shown == id) {
                    this.notice = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The notice, as a small card floating over the foot of the window.
    fn notice_view(&self, cx: &App) -> Option<AnyElement> {
        let (text, id) = self.notice.clone()?;
        let tokens = Tokens::global(cx);
        Some(
            div()
                .absolute()
                .bottom(px(24.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(ginka_ui::motion::rise_in(
                    ("notice", id as usize),
                    div()
                        .px_3()
                        .py_1p5()
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .text_sm()
                        .text_color(tokens.colors().text_primary)
                        .child(text),
                ))
                .into_any_element(),
        )
    }
}

/// Searching conversations and files at once (⌘⇧F), while it is open.
struct Everywhere {
    query: Entity<InputState>,
    /// What was last searched for.
    typed: String,
    found: Vec<ginka_ui::search::Found>,
    /// Which result Return opens.
    chosen: usize,
    loading: bool,
    /// Counts searches, so a slow answer to an older query is dropped.
    asked: u64,
    /// What there is to say about similarity search, such as that it is off.
    similar: Option<String>,
}

impl Shell {
    fn on_search_everywhere(
        &mut self,
        _: &SearchEverywhere,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.everywhere.take().is_some() {
            cx.notify();
            return;
        }
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("everywhere.placeholder").to_string())
        });
        query.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&query, |this, query, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let typed = query.read(cx).value().to_string();
                this.search_everywhere(typed, cx);
            }
        })
        .detach();
        self.everywhere = Some(Everywhere {
            query,
            typed: String::new(),
            found: Vec::new(),
            chosen: 0,
            loading: false,
            asked: 0,
            similar: None,
        });
        cx.notify();
    }

    /// Ask for conversation lines everywhere and for files in the project on
    /// screen, together; an answer to a query already typed past is dropped.
    /// What only means something like it follows, once the typing pauses.
    fn search_everywhere(&mut self, typed: String, cx: &mut Context<Self>) {
        let project = self
            .session
            .as_ref()
            .map(|row| ProjectName(row.origin.to_string()))
            .or_else(|| self.target_project.clone());
        let Some(everywhere) = self.everywhere.as_mut() else {
            return;
        };
        everywhere.typed = typed.clone();
        everywhere.asked += 1;
        everywhere.chosen = 0;
        let asked = everywhere.asked;
        if typed.trim().chars().count() < 2 {
            everywhere.found.clear();
            everywhere.loading = false;
            cx.notify();
            return;
        }
        everywhere.loading = true;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (reading, query) = (link.clone(), typed.clone());
            let (conversations, (files, lines)) = cx
                .background_spawn(async move {
                    let conversations = reading
                        .search_all_sessions(query.clone())
                        .await
                        .unwrap_or_default();
                    let files = match project {
                        Some(project) => reading.search_project(&project, &query).await,
                        None => (Vec::new(), Vec::new()),
                    };
                    (conversations, files)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(everywhere) = this.everywhere.as_mut()
                    && everywhere.asked == asked
                {
                    everywhere.found = ginka_ui::search::everywhere(
                        conversations,
                        files,
                        lines,
                        ginka_ui::search::PER_GROUP,
                    );
                    everywhere.loading = false;
                    cx.notify();
                }
            })
            .ok();
            // Each takes the model some tens of milliseconds.
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let still = |this: &Self| {
                let everywhere = this.everywhere.as_ref();
                everywhere.is_some_and(|everywhere| everywhere.asked == asked)
            };
            if !this.update(cx, |this, _| still(this)).unwrap_or_default() {
                return;
            }
            let Some((state, conversations, files)) = cx
                .background_spawn(async move { link.search_similar(typed).await })
                .await
            else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(everywhere) = this.everywhere.as_mut()
                    && everywhere.asked == asked
                {
                    everywhere.found = ginka_ui::search::with_similar(
                        std::mem::take(&mut everywhere.found),
                        conversations,
                        files,
                    );
                    everywhere.similar = ginka_ui::search::similar_notice(&state);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn everywhere_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(everywhere) = self.everywhere.as_mut() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                self.everywhere = None;
                cx.notify();
            }
            "down" => {
                everywhere.chosen =
                    (everywhere.chosen + 1).min(everywhere.found.len().saturating_sub(1));
                cx.notify();
            }
            "up" => {
                everywhere.chosen = everywhere.chosen.saturating_sub(1);
                cx.notify();
            }
            "enter" => {
                if let Some(found) = everywhere.found.get(everywhere.chosen).cloned() {
                    self.open_found(found, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Go to a result: a conversation opens searched for the same words, or
    /// where it says something like them; a file opens in the Files editor.
    fn open_found(
        &mut self,
        found: ginka_ui::search::Found,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ginka_ui::search::Found;
        let typed = self
            .everywhere
            .take()
            .map(|everywhere| everywhere.typed)
            .unwrap_or_default();
        match found {
            Found::Conversation(hit) => {
                if self.session.as_ref().map(|row| &row.workspace) == Some(&hit.workspace) {
                    self.find_in_conversation(typed, window, cx);
                } else {
                    self.pending_transcript_query = Some((hit.workspace.clone(), typed));
                    self.sidebar.update(cx, |sidebar, cx| {
                        sidebar.select_workspace(&hit.workspace, cx)
                    });
                }
            }
            Found::SimilarConversation(hit) => {
                self.pending_conversation = Some((hit.workspace.clone(), hit.session.clone()));
                self.pending_entry = Some((hit.session, hit.seq));
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.select_workspace(&hit.workspace, cx)
                });
                self.show_pending_conversation(cx);
                self.show_pending_entry(cx);
            }
            Found::File(file) => self.open_workspace_file(file.workspace, file.path, window, cx),
            Found::Line(line) | Found::SimilarFile(line) => {
                self.open_workspace_file(line.workspace, line.path, window, cx)
            }
        }
        cx.notify();
    }

    /// Open the conversation's own search with `query` already in it.
    fn find_in_conversation(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.on_find_transcript(&FindTranscript, window, cx);
        if let Some(search) = self.transcript_search.as_ref() {
            search
                .query
                .update(cx, |field, cx| field.set_value(query, window, cx));
        }
    }

    /// The dialog: a field, and what was found in groups.
    fn everywhere_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use ginka_ui::search::Found;
        let everywhere = self.everywhere.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let chosen = everywhere.chosen;
        let heading = |key: &str| {
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_xs()
                .text_color(tokens.colors().text_muted)
                .child(rust_i18n::t!(key).to_string())
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut last_kind = "";
        for (index, found) in everywhere.found.iter().enumerate() {
            let (kind, icon, primary, secondary) = match found {
                Found::Conversation(hit) => (
                    "everywhere.conversations",
                    Icon::new(IconName::Inbox),
                    hit.excerpt.clone(),
                    hit.title.clone().unwrap_or_else(|| hit.workspace.0.clone()),
                ),
                Found::File(file) => (
                    "everywhere.files",
                    Icon::new(IconName::File),
                    file.path.clone(),
                    file.workspace.0.clone(),
                ),
                Found::Line(line) => (
                    "everywhere.lines",
                    Icon::new(IconName::Search),
                    line.text.trim().to_string(),
                    format!("{}:{} · {}", line.path, line.line, line.workspace.0),
                ),
                Found::SimilarConversation(hit) => (
                    "everywhere.similar.conversations",
                    Icon::new(IconName::Inbox),
                    hit.excerpt.clone(),
                    hit.title.clone().unwrap_or_else(|| hit.workspace.0.clone()),
                ),
                // The file leads: no word in its line says why it is here.
                Found::SimilarFile(line) => (
                    "everywhere.similar.files",
                    Icon::new(IconName::File),
                    format!("{}:{}  {}", line.path, line.line, line.text.trim()),
                    line.workspace.0.clone(),
                ),
            };
            if kind != last_kind {
                rows.push(heading(kind).into_any_element());
                last_kind = kind;
            }
            let open = found.clone();
            rows.push(
                h_flex()
                    .id(("everywhere-result", index))
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .items_center()
                    .rounded(px(tokens.radius.control))
                    .when(index == chosen, |this| {
                        this.bg(tokens.colors().row_active())
                    })
                    .cursor_pointer()
                    .hover(|this| this.bg(tokens.colors().row_hover()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_found(open.clone(), window, cx)
                    }))
                    .child(icon.size_3p5().text_color(tokens.colors().text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(primary),
                    )
                    .child(
                        div()
                            .max_w(px(220.))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .truncate()
                            .child(secondary),
                    )
                    .into_any_element(),
            );
        }
        let similar = everywhere
            .similar
            .clone()
            .filter(|_| everywhere.typed.trim().chars().count() >= 2);
        let status = if everywhere.loading {
            Some(rust_i18n::t!("everywhere.searching").to_string())
        } else if everywhere.found.is_empty() && everywhere.typed.trim().chars().count() >= 2 {
            Some(rust_i18n::t!("everywhere.nothing").to_string())
        } else {
            None
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .justify_center()
                .items_center()
                .child(
                    v_flex()
                        .id("everywhere")
                        .w(px(640.))
                        .max_h(px(480.))
                        .overflow_hidden()
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            this.everywhere_key(event, window, cx)
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .border_b_1()
                                .border_color(tokens.colors().border_subtle)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size_3p5()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .child(ginka_ui::field::input(&everywhere.query)),
                                ),
                        )
                        .child(
                            v_flex()
                                .id("everywhere-results")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .p_1()
                                .children(rows)
                                .children(status.into_iter().chain(similar).map(|status| {
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(status)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// Bringing in a conversation an agent's CLI started, while its dialog is open.
struct ResumeCli {
    /// The workspace whose directory was looked in.
    workspace: WorkspaceId,
    /// What the workspace is called, for the dialog's line.
    label: SharedString,
    filter: Entity<InputState>,
    /// `None` until the daemon has answered.
    sessions: Option<Vec<ginka_protocol::model::CliSession>>,
    /// Which row Return resumes.
    chosen: usize,
    /// A resume is under way; a second click would make two sessions.
    busy: bool,
    error: Option<String>,
}

impl Shell {
    /// Open the dialog for the workspace on screen and ask what its CLIs kept.
    fn open_resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resume.take().is_some() {
            cx.notify();
            return;
        }
        let Some(row) = self.session.as_ref() else {
            return;
        };
        let workspace = row.workspace.clone();
        let label = SharedString::from(format!("{} · {}", row.origin, row.branch));
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("resume.placeholder").to_string())
        });
        filter.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(resume) = this.resume.as_mut()
            {
                resume.chosen = 0;
                cx.notify();
            }
        })
        .detach();
        self.resume = Some(ResumeCli {
            workspace: workspace.clone(),
            label,
            filter,
            sessions: None,
            chosen: 0,
            busy: false,
            error: None,
        });
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = workspace.clone();
            let listed = cx
                .background_spawn(async move { link.cli_sessions(&asked).await })
                .await;
            this.update(cx, |this, cx| {
                if let Some(resume) = this.resume.as_mut()
                    && resume.workspace == workspace
                {
                    match listed {
                        Ok(sessions) => resume.sessions = Some(sessions),
                        Err(error) => {
                            resume.sessions = Some(Vec::new());
                            resume.error = Some(error);
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The rows the filter leaves.
    fn resume_rows(&self, cx: &App) -> Vec<ginka_protocol::model::CliSession> {
        let Some(resume) = self.resume.as_ref() else {
            return Vec::new();
        };
        let typed = resume.filter.read(cx).value().to_string();
        ginka_ui::resume::filter(resume.sessions.as_deref().unwrap_or_default(), &typed)
    }

    fn resume_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.resume_rows(cx);
        let Some(resume) = self.resume.as_mut() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => {
                self.resume = None;
                cx.notify();
            }
            "down" => {
                resume.chosen = (resume.chosen + 1).min(rows.len().saturating_sub(1));
                cx.notify();
            }
            "up" => {
                resume.chosen = resume.chosen.saturating_sub(1);
                cx.notify();
            }
            "enter" => {
                if let Some(chosen) = rows.get(resume.chosen).cloned() {
                    self.resume_cli_session(chosen, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Adopt the conversation and show it, as a fork is shown.
    fn resume_cli_session(
        &mut self,
        chosen: ginka_protocol::model::CliSession,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(resume) = self.resume.as_mut() else {
            return;
        };
        if resume.busy {
            return;
        }
        resume.busy = true;
        resume.error = None;
        let workspace = resume.workspace.clone();
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let requesting = link.clone();
            let adopted = cx
                .background_spawn(async move {
                    requesting
                        .adopt_cli_session(&workspace, chosen.agent, chosen.vendor_session_id)
                        .await
                })
                .await;
            match adopted {
                Err(error) => {
                    this.update(cx, |this, cx| {
                        if let Some(resume) = this.resume.as_mut() {
                            resume.busy = false;
                            resume.error =
                                Some(rust_i18n::t!("resume.failed", error = error).to_string());
                        }
                        cx.notify();
                    })
                    .ok();
                }
                Ok(adopted) => {
                    this.update(cx, |this, cx| {
                        this.resume = None;
                        this.transcript = Transcript::new();
                        this.transcript_of = None;
                        this.transcript_search = None;
                        this.session_state = Some(adopted.state);
                        this.checkpoints.clear();
                        this.rewinding = None;
                        this.forking = None;
                        this.chosen_agent = None;
                        this.chosen_model = None;
                        this.chosen_reasoning_effort = None;
                        this.chosen_service_tier = None;
                        this.chosen_account = None;
                        cx.notify();
                    })
                    .ok();
                    if let Ok(Some(showing)) = pull_rows(&this, &link, cx).await
                        && showing == adopted.id
                    {
                        let _ = pull_transcript(&this, &link, showing, cx).await;
                    }
                }
            }
        })
        .detach();
    }

    /// The dialog: which folder, a filter, and the conversations found.
    fn resume_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let resume = self.resume.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let rows = self.resume_rows(cx);
        let now = chrono::Utc::now().timestamp();
        let chosen = resume.chosen.min(rows.len().saturating_sub(1));
        let status = match (&resume.sessions, &resume.error) {
            (_, Some(error)) => Some(error.clone()),
            (None, None) => Some(rust_i18n::t!("resume.loading").to_string()),
            (Some(_), None) if rows.is_empty() => Some(rust_i18n::t!("resume.empty").to_string()),
            _ => None,
        };
        let busy = resume.busy;
        // One conversation is a click away as it is.
        let offers_all = resume
            .sessions
            .as_ref()
            .is_some_and(|sessions| sessions.len() > 1);
        let items: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(index, session)| {
                let detail = ginka_ui::resume::detail(&session, now);
                let title = session.title.clone();
                let open = session.clone();
                v_flex()
                    .id(("resume-row", index))
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_0p5()
                    .rounded(px(tokens.radius.control))
                    .when(index == chosen, |this| {
                        this.bg(tokens.colors().row_active())
                    })
                    .when(!busy, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_hover()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.resume_cli_session(open.clone(), window, cx)
                            }))
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(detail),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .child(
                    v_flex()
                        .id("resume")
                        .mt(px(110.))
                        .w(px(560.))
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                            this.resume_key(event, window, cx)
                        }))
                        .child(
                            v_flex()
                                .px_3()
                                .pt_3()
                                .pb_2()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(tokens.colors().text_primary)
                                        .child(rust_i18n::t!("resume.title").to_string()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(
                                            rust_i18n::t!(
                                                "resume.subtitle",
                                                workspace = resume.label.clone()
                                            )
                                            .to_string(),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_2()
                                .items_center()
                                .border_y_1()
                                .border_color(tokens.colors().border_subtle)
                                .child(
                                    Icon::new(IconName::Search)
                                        .size_3p5()
                                        .text_color(tokens.colors().text_muted),
                                )
                                .child(div().flex_1().child(ginka_ui::field::input(&resume.filter)))
                                .when(offers_all, |bar| {
                                    bar.child(
                                        Button::new("resume-import-all")
                                            .ghost()
                                            .small()
                                            .disabled(busy)
                                            .label(rust_i18n::t!("resume.import_all").to_string())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.import_workspace_project(cx)
                                            })),
                                    )
                                }),
                        )
                        .child(
                            v_flex()
                                .id("resume-results")
                                .max_h(px(380.))
                                .overflow_y_scroll()
                                .p_1()
                                .children(items)
                                .children(status.map(|status| {
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(status)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// The providers whose CLI can be pointed at another login's directory.
const PROVIDERS_WITH_LOGINS: [&str; 2] = ["claude", "codex"];

/// What the Logins section of Settings can do to a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoginAction {
    /// Share the provider's conversations.
    Share,
    /// Spend an earned reset.
    Reset,
    /// Forget it, keeping its directory.
    Remove,
}

impl LoginAction {
    /// Whether it is asked about a second time, because it cannot be undone
    /// by pressing another button.
    fn asks_twice(self) -> bool {
        self != Self::Share
    }
}

impl Shell {
    /// Settings → Logins: every login of every provider that can have more
    /// than one, and what can be done to each.
    fn logins_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let now = crate::daemon::now();
        let mut accounts: Vec<&ginka_protocol::model::Account> =
            self.accounts
                .iter()
                .filter(|account| {
                    // One that can only be given a key is a row once it is here.
                    PROVIDERS_WITH_LOGINS.contains(&account.provider.as_str())
                        || (account.takes_api_key
                            && self.agents.iter().any(|agent| {
                                agent.installed && agent.id == account.provider.as_str()
                            }))
                })
                .collect();
        accounts.sort_by_key(|account| (account.provider.to_string(), !account.is_default));
        let rows: Vec<AnyElement> =
            accounts
                .into_iter()
                .map(|account| {
                    let credits = ginka_ui::accounts::snapshot_of(&self.plans, &account.id)
                        .and_then(|snapshot| snapshot.usage.reset_credits)
                        .filter(|count| *count > 0);
                    let mut detail: Vec<String> = Vec::new();
                    detail.extend(account.identity.as_ref().and_then(|who| who.summary()));
                    detail.extend(self.account_note(account, now));
                    detail.extend(credits.map(|count| {
                        rust_i18n::t!("account.reset.held", count = count).to_string()
                    }));
                    if !account.shared && !account.is_default {
                        detail.push(rust_i18n::t!("composer.account.apart").to_string());
                    }
                    let mut actions = Vec::new();
                    if account.signed_in == Some(false) {
                        let id = account.id.clone();
                        actions.push(
                            Button::new(SharedString::from(format!("login-sign-in:{}", id.0)))
                                .ghost()
                                .compact()
                                .small()
                                .label(rust_i18n::t!("settings.logins.sign_in").to_string())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.sign_in_from_settings(id.clone(), window, cx);
                                })),
                        );
                    }
                    if account.takes_api_key {
                        let id = account.id.clone();
                        actions.push(
                            Button::new(SharedString::from(format!("login-key:{}", id.0)))
                                .ghost()
                                .compact()
                                .small()
                                .label(rust_i18n::t!("settings.logins.key").to_string())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_login_key(id.clone(), window, cx);
                                })),
                        );
                    }
                    if !account.shared && !account.is_default {
                        actions.push(self.login_button(LoginAction::Share, &account.id, cx));
                    }
                    if credits.is_some() {
                        actions.push(self.login_button(LoginAction::Reset, &account.id, cx));
                    }
                    if !account.is_default {
                        actions.push(self.login_button(LoginAction::Remove, &account.id, cx));
                    }
                    h_flex()
                        .w_full()
                        .py_2()
                        .gap_3()
                        .items_center()
                        .border_b_1()
                        .border_color(tokens.colors().border_subtle)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(tokens.colors().text_primary)
                                        .truncate()
                                        .child(format!("{} · {}", account.label, account.provider)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_secondary)
                                        .truncate()
                                        .child(detail.join(" · ")),
                                )
                                .children(account.home.as_ref().map(|home| {
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .truncate()
                                        .child(home.display().to_string())
                                })),
                        )
                        .children(actions)
                        .into_any_element()
                })
                .collect();
        let add = PROVIDERS_WITH_LOGINS.into_iter().filter_map(|provider| {
            let agent = self.agents.iter().find(|agent| agent.id == provider)?;
            Some(
                Button::new(SharedString::from(format!("login-add:{provider}")))
                    .outline()
                    .compact()
                    .small()
                    .label(
                        rust_i18n::t!("composer.account.add", agent = agent.display_name)
                            .to_string(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_add_account(provider.to_string(), window, cx);
                    })),
            )
        });
        v_flex()
            .w_full()
            .py_2()
            .gap_1()
            .children(rows)
            .child(h_flex().gap_2().children(add))
            .into_any_element()
    }

    fn login_button(
        &self,
        action: LoginAction,
        account: &ginka_protocol::AccountId,
        cx: &mut Context<Self>,
    ) -> Button {
        let armed = self.login_armed.as_ref() == Some(&(action, account.clone()));
        let label = match (action, armed) {
            (LoginAction::Share, _) => "settings.logins.share",
            (LoginAction::Reset, false) => "settings.logins.reset",
            (LoginAction::Reset, true) => "settings.logins.reset_confirm",
            (LoginAction::Remove, false) => "settings.logins.remove",
            (LoginAction::Remove, true) => "settings.logins.remove_confirm",
        };
        let account = account.clone();
        Button::new(SharedString::from(format!(
            "login-{action:?}:{}",
            account.0
        )))
        .ghost()
        .compact()
        .small()
        .label(rust_i18n::t!(label).to_string())
        .on_click(cx.listener(move |this, _, _, cx| {
            this.act_on_login(action, account.clone(), cx);
        }))
    }

    fn act_on_login(
        &mut self,
        action: LoginAction,
        account: ginka_protocol::AccountId,
        cx: &mut Context<Self>,
    ) {
        let asked = (action, account.clone());
        if action.asks_twice() && self.login_armed.as_ref() != Some(&asked) {
            self.login_armed = Some(asked);
            cx.notify();
            return;
        }
        self.login_armed = None;
        cx.notify();
        let label = self
            .accounts
            .iter()
            .find(|known| known.id == account)
            .map_or_else(|| account.0.clone(), |known| known.label.clone());
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            use ginka_protocol::model::ResetOutcome;
            let notice = cx
                .background_spawn(async move {
                    match action {
                        LoginAction::Share => link.share_account(&account).await.map(|()| {
                            Some(rust_i18n::t!("settings.logins.shared", login = label).to_string())
                        }),
                        LoginAction::Remove => link.remove_account(&account).await.map(|()| None),
                        LoginAction::Reset => link.spend_reset(&account).await.map(|outcome| {
                            let key = match outcome {
                                ResetOutcome::Reset => "account.reset.done",
                                ResetOutcome::NothingToReset => "account.reset.nothing",
                                ResetOutcome::NoCredit => "account.reset.none",
                            };
                            Some(rust_i18n::t!(key).to_string())
                        }),
                    }
                })
                .await;
            // The daemon pushes the list; only what it does not say is said.
            if let Some(notice) = notice.unwrap_or_else(Some) {
                this.update(cx, |this, cx| this.show_notice(notice, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Sign a login in from Settings, which covers the terminal it happens
    /// in: close it first.
    fn sign_in_from_settings(
        &mut self,
        account: ginka_protocol::AccountId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_sign_in_dock(cx) {
            self.sign_in(account, window, cx);
        }
    }

    /// Leave the settings for the dock a sign-in is about to open in. `false`
    /// when there is no workspace to have one, which the reader is told.
    fn show_sign_in_dock(&mut self, cx: &mut Context<Self>) -> bool {
        if self.session.is_none() {
            self.show_notice(
                rust_i18n::t!("settings.logins.no_workspace").to_string(),
                cx,
            );
            return false;
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_place(crate::sidebar::Place::Workspace, cx)
        });
        self.bring_terminals_on_screen(cx);
        cx.notify();
        true
    }
}

/// Every directory the agents' CLIs have been run in, while the dialog that
/// brings their conversations in is open.
struct ImportCli {
    filter: Entity<InputState>,
    /// `None` until the daemon has answered.
    directories: Option<Vec<ginka_protocol::model::CliDirectory>>,
    /// Which row Return imports.
    chosen: usize,
    /// An import is under way.
    busy: bool,
    error: Option<String>,
}

impl Shell {
    /// Open the import dialog and ask what the CLIs keep on this machine.
    fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.import.take().is_some() {
            cx.notify();
            return;
        }
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(rust_i18n::t!("import.placeholder").to_string())
        });
        filter.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(import) = this.import.as_mut()
            {
                import.chosen = 0;
                cx.notify();
            }
        })
        .detach();
        self.import = Some(ImportCli {
            filter,
            directories: None,
            chosen: 0,
            busy: false,
            error: None,
        });
        cx.notify();
        self.read_cli_directories(cx);
    }

    fn read_cli_directories(&self, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let listed = cx
                .background_spawn(async move { link.cli_directories().await })
                .await;
            this.update(cx, |this, cx| {
                if let Some(import) = this.import.as_mut() {
                    match listed {
                        Ok(directories) => import.directories = Some(directories),
                        Err(error) => {
                            import.directories = Some(Vec::new());
                            import.error = Some(error);
                        }
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The directories the filter leaves.
    fn import_rows(&self, cx: &App) -> Vec<ginka_protocol::model::CliDirectory> {
        let Some(import) = self.import.as_ref() else {
            return Vec::new();
        };
        let typed = import.filter.read(cx).value().to_string();
        ginka_ui::resume::filter_directories(
            import.directories.as_deref().unwrap_or_default(),
            &typed,
        )
    }

    fn import_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let rows = self.import_rows(cx);
        let Some(import) = self.import.as_mut() else {
            return;
        };
        match event.keystroke.key.as_str() {
            "escape" => self.import = None,
            "down" => import.chosen = (import.chosen + 1).min(rows.len().saturating_sub(1)),
            "up" => import.chosen = import.chosen.saturating_sub(1),
            "enter" => {
                if let Some(chosen) = rows.get(import.chosen).cloned() {
                    self.import_directory(chosen, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    /// Bring a directory's conversations in, making it a project first when
    /// it is not one, and leave the dialog open for the next.
    fn import_directory(
        &mut self,
        directory: ginka_protocol::model::CliDirectory,
        cx: &mut Context<Self>,
    ) {
        let Some(import) = self.import.as_mut().filter(|import| !import.busy) else {
            return;
        };
        import.busy = true;
        import.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let imported = cx
                .background_spawn(async move {
                    let project = match directory.project {
                        Some(project) => project,
                        None => link.add_project(directory.path.clone(), None).await?.name,
                    };
                    link.import_cli_sessions(&project).await
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(import) = this.import.as_mut() {
                    import.busy = false;
                    import.error = imported.as_ref().err().cloned();
                }
                if let Ok(count) = imported {
                    this.show_notice(rust_i18n::t!("import.done", count = count).to_string(), cx);
                    this.read_cli_directories(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Bring in everything the CLIs keep for the project on screen, from the
    /// resume dialog.
    fn import_workspace_project(&mut self, cx: &mut Context<Self>) {
        let Some(resume) = self.resume.as_mut().filter(|resume| !resume.busy) else {
            return;
        };
        let Some((project, _)) = resume.workspace.parts() else {
            return;
        };
        resume.busy = true;
        resume.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let imported = cx
                .background_spawn(async move { link.import_cli_sessions(&project).await })
                .await;
            this.update(cx, |this, cx| {
                match imported {
                    Ok(count) => {
                        this.resume = None;
                        this.show_notice(
                            rust_i18n::t!("import.done", count = count).to_string(),
                            cx,
                        );
                    }
                    Err(error) => {
                        if let Some(resume) = this.resume.as_mut() {
                            resume.busy = false;
                            resume.error = Some(error);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Carry the conversation on in the agent's own CLI, in a terminal tab.
    fn open_in_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        self.bring_terminals_on_screen(cx);
        let (rows, cols) = self.dock_size();
        let link = self.link.clone();
        self.terminal_focus.focus(window, cx);
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { link.open_in_cli(&session, rows, cols).await })
                .await;
            this.update(cx, |this, cx| {
                match opened {
                    Ok(terminal) => {
                        let title = this.terminals.tabs().len() + 1;
                        this.terminal_search = None;
                        this.terminals
                            .open(terminal, format!("shell {title}"), rows, cols);
                        this.resize_terminal(cx);
                        this.persist();
                        // The tab takes the name the daemon gave it.
                        this.adopt_terminals(cx);
                    }
                    Err(error) => this.show_notice(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Put the command that does the same on the clipboard.
    fn copy_cli_command(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().and_then(|row| row.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let line = cx
                .background_spawn(async move { link.resume_command(&session).await })
                .await;
            this.update(cx, |this, cx| {
                let notice = match line {
                    Ok(line) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(line));
                        rust_i18n::t!("session.cli.copied").to_string()
                    }
                    Err(error) => error,
                };
                this.show_notice(notice, cx);
            })
            .ok();
        })
        .detach();
    }

    /// The dialog: a filter, and the directories found.
    fn import_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let import = self.import.as_ref()?;
        let tokens = Tokens::global(cx).clone();
        let rows = self.import_rows(cx);
        let now = chrono::Utc::now().timestamp();
        let chosen = import.chosen.min(rows.len().saturating_sub(1));
        let status = match (&import.directories, &import.error) {
            (_, Some(error)) => Some(error.clone()),
            (None, None) => Some(rust_i18n::t!("import.loading").to_string()),
            (Some(_), None) if rows.is_empty() => Some(rust_i18n::t!("import.empty").to_string()),
            _ => None,
        };
        let busy = import.busy;
        let items: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(index, directory)| {
                let detail = ginka_ui::resume::directory_detail(&directory, now);
                let path = directory.path.display().to_string();
                v_flex()
                    .id(("import-row", index))
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_0p5()
                    .rounded(px(tokens.radius.control))
                    .when(index == chosen, |this| {
                        this.bg(tokens.colors().row_active())
                    })
                    .when(!busy, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(tokens.colors().row_hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.import_directory(directory.clone(), cx)
                            }))
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(tokens.colors().text_primary)
                            .truncate()
                            .child(path),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.colors().text_muted)
                            .child(detail),
                    )
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .child(
                    v_flex()
                        .id("import")
                        .mt(px(110.))
                        .w(px(560.))
                        .rounded(px(tokens.radius.surface))
                        .bg(tokens.colors().popover())
                        .border_1()
                        .border_color(tokens.colors().border_strong)
                        .shadow(tokens.colors().float_shadow())
                        .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                            this.import_key(event, cx)
                        }))
                        .child(
                            v_flex()
                                .px_3()
                                .pt_3()
                                .pb_2()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(tokens.colors().text_primary)
                                        .child(rust_i18n::t!("import.title").to_string()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(rust_i18n::t!("import.subtitle").to_string()),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .px_3()
                                .py_2()
                                .border_y_1()
                                .border_color(tokens.colors().border_subtle)
                                .child(ginka_ui::field::input(&import.filter)),
                        )
                        .child(
                            v_flex()
                                .id("import-results")
                                .max_h(px(380.))
                                .overflow_y_scroll()
                                .p_1()
                                .children(items)
                                .children(status.map(|status| {
                                    div()
                                        .px_3()
                                        .py_2()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(status)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

/// A path as the reader typed it, with a leading `~` spelled out. The daemon
/// is on this host whenever a directory can be named here.
fn expand_home(typed: &str) -> PathBuf {
    match (typed.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(typed),
    }
}

/// How long a notice stays.
const NOTICE_FOR: Duration = Duration::from_millis(2600);

/// The hover group a transcript message and its actions share.
fn message_group(index: usize) -> SharedString {
    SharedString::from(format!("message-{index}"))
}

/// A window-covering overlay — a dialog and the scrim under it — faded in.
fn overlay_fade(id: &'static str, overlay: AnyElement) -> AnyElement {
    ginka_ui::motion::fade_in(
        id,
        div().absolute().top_0().left_0().size_full().child(overlay),
    )
    .into_any_element()
}

/// A panel's content as it comes in or goes: a fade, and a short slide from
/// the edge it lives on (`side`: -1 left, 1 right, 0 from below).
fn panel_entrance(
    content: Div,
    motion: Option<ginka_ui::motion::Transition>,
    side: f32,
) -> AnyElement {
    let Some(motion) = motion else {
        return content.into_any_element();
    };
    const TRAVEL: f32 = 14.;
    let opening = motion.opening;
    content
        .relative()
        .with_animation(
            ("panel-motion", motion.id as usize),
            Animation::new(ginka_ui::motion::PANEL).with_easing(ginka_ui::motion::ease_out),
            move |content, delta| {
                // How far in the panel is: 0 is gone, 1 is settled.
                let shown = if opening { delta } else { 1.0 - delta };
                let offset = px(TRAVEL * (1.0 - shown));
                let content = content.opacity(shown);
                if side < 0.0 {
                    content.left(-offset)
                } else if side > 0.0 {
                    content.left(offset)
                } else {
                    content.top(offset)
                }
            },
        )
        .into_any_element()
}

/// The workspace's terminals, drawn in the right panel's Terminal tab.
///
/// The shell owns the terminals, as it does for the dock; this only draws
/// them where the tab is, and reports how much room the tab gives them so
/// the shells are laid out for it.
pub struct TerminalHost {
    shell: WeakEntity<Shell>,
}

impl TerminalHost {
    fn new(shell: &Entity<Shell>, cx: &mut Context<Self>) -> Self {
        cx.observe(shell, |_, _, cx| cx.notify()).detach();
        Self {
            shell: shell.downgrade(),
        }
    }
}

impl Render for TerminalHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shell) = self.shell.upgrade() else {
            return div().into_any_element();
        };
        let terminals = shell.update(cx, |shell, cx| shell.terminal_dock(cx).into_any_element());
        let measured = shell.downgrade();
        div()
            .relative()
            .size_full()
            .child(terminals)
            .child(
                canvas(
                    move |bounds, _, cx| {
                        measured
                            .update(cx, |shell, cx| {
                                shell.terminal_area_measured(bounds.size, cx)
                            })
                            .ok();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }
}

/// Localize known levels and keep custom provider labels intact.
fn effort_name(model: &ProviderModel, effort: Option<&str>) -> String {
    match effort {
        None => rust_i18n::t!("composer.effort.default").to_string(),
        Some(id @ ("low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "persistent")) => {
            let key = format!("composer.effort.{id}");
            rust_i18n::t!(&key).to_string()
        }
        Some(id) => ginka_ui::models::effort_label(model, effort)
            .unwrap_or(id)
            .to_string(),
    }
}

/// Leave half a thumb at each end so the first and last stops are fully visible.
fn effort_track(slider: &Entity<SliderState>, cx: &App) -> impl IntoElement {
    let colors = *Tokens::global(cx).colors();
    let state = slider.read(cx);
    let stops = state.max_value() as usize;
    let selected = state.value().end() as usize;
    let position = |index: usize| relative(index as f32 / stops as f32);
    let ticks = (0..=stops).map(|i| {
        div()
            .absolute()
            .left(position(i))
            .top(px(10.))
            .ml(-px(2.))
            .size(px(4.))
            .rounded_full()
            .bg(if i < selected {
                colors.bg_window_opaque().opacity(0.55)
            } else {
                colors.text_muted
            })
    });
    Slider::new(slider).w_full().child(
        SliderTrack::new(slider)
            .w_full()
            .rounded_full()
            .bg(colors.row_active())
            .px(px(12.))
            .cursor_pointer()
            .child(
                SliderIndicator::new(slider)
                    .relative()
                    .w_full()
                    .h(px(24.))
                    .child(
                        div()
                            .absolute()
                            .left(-px(12.))
                            .h_full()
                            .w(px(24.))
                            .rounded_full()
                            .bg(colors.accent),
                    )
                    .child(
                        div()
                            .absolute()
                            .h_full()
                            .w(position(selected))
                            .bg(colors.effort_gradient()),
                    )
                    .children(ticks)
                    .child(
                        SliderThumb::new(slider)
                            .absolute()
                            .top_0()
                            .left(position(selected))
                            .ml(-px(12.))
                            .size(px(24.))
                            .rounded_full()
                            .bg(colors.text_primary)
                            .border_1()
                            .border_color(colors.border_strong),
                    ),
            ),
    )
}
