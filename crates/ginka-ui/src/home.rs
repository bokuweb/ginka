//! The home screen: what the centre column offers before there is a
//! conversation in it.
//!
//! A window with nothing selected is the ordinary way this app opens — the
//! first run, and every "new chat" after it — so the empty centre column is a
//! front door rather than an error state. It asks one question, names the
//! project the answer would run in, and offers four ways to start typing.
//!
//! The strings and the starter prompts live here rather than in the view so
//! they can be tested and translated in one place (`AGENTS.md` rule 8).

use crate::assets::icon;
use crate::board::{Column, columns};
use crate::workspace::SessionRow;
use ginka_protocol::model::{AgentStatus, SessionState};
use gpui::SharedString;

/// One of the four ways in the home screen offers.
///
/// Choosing one fills the composer rather than sending it: the starter is the
/// first half of a sentence the reader finishes, and a prompt that sent itself
/// would start an agent on a question nobody asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Starter {
    /// Stable across a language change, so a view can key an element by it.
    pub id: &'static str,
    /// The mark on the card, as [`gpui_component::Icon::path`] wants it.
    pub icon: &'static str,
    /// What the card says.
    pub label: SharedString,
    /// What it puts in the composer.
    pub prompt: SharedString,
}

/// How many conversations each of the home screen's cards names. More is the
/// agents board's work; this is the handful worth a glance before typing.
const CARD_ROWS: usize = 4;

/// Why a conversation is on the home screen, which is also what its button
/// offers to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The agent asked something and is waiting for the answer.
    Asked,
    /// The last run failed.
    Failed,
    /// The worktree is stopped on merge conflicts.
    Conflict,
    /// The last run finished and left changes to look at.
    Review,
    /// The last run finished and left nothing behind.
    Done,
}

impl Reason {
    /// Why `row` is waiting, read from its own state.
    pub fn of(row: &SessionRow) -> Self {
        if row.status.conflict {
            return Self::Conflict;
        }
        match (row.session_state, Column::of(row)) {
            (Some(SessionState::AwaitingInput), _) => Self::Asked,
            (Some(SessionState::Failed), _) => Self::Failed,
            (_, Column::Review) => Self::Review,
            _ => Self::Done,
        }
    }

    /// The line under the title.
    pub fn label(self) -> String {
        match self {
            Self::Asked => rust_i18n::t!("home.reason.asked"),
            Self::Failed => rust_i18n::t!("home.reason.failed"),
            Self::Conflict => rust_i18n::t!("home.reason.conflict"),
            Self::Review => rust_i18n::t!("home.reason.review"),
            Self::Done => rust_i18n::t!("home.reason.done"),
        }
        .to_string()
    }

    /// The button: the verb for what is waiting, not a general "open".
    pub fn action(self) -> String {
        match self {
            Self::Asked => rust_i18n::t!("home.action.answer"),
            Self::Review => rust_i18n::t!("home.action.review"),
            Self::Failed | Self::Conflict | Self::Done => rust_i18n::t!("home.action.open"),
        }
        .to_string()
    }
}

/// The conversations the home screen offers to return to.
#[derive(Debug, Default)]
pub struct Returning<'a> {
    /// Waiting on the reader, and how many there are in all.
    pub needs_you: (Vec<(&'a SessionRow, Reason)>, usize),
    /// Finished ones, the most recent first, and how many there are in all.
    pub pick_up: (Vec<(&'a SessionRow, Reason)>, usize),
}

impl Returning<'_> {
    /// Nothing to return to: the home screen offers its starters instead.
    pub fn is_empty(&self) -> bool {
        self.needs_you.1 == 0 && self.pick_up.1 == 0
    }
}

/// What is worth returning to, from the same sorting the agents board uses.
///
/// A workspace nobody has talked in is not somewhere the reader left off, and
/// one that is running needs nothing from them, so neither is listed.
pub fn returning(rows: &[SessionRow]) -> Returning<'_> {
    let mut returning = Returning::default();
    for (column, members) in columns(rows, None) {
        let members = members
            .into_iter()
            .filter(|row| row.session.is_some() || row.status.conflict)
            .map(|row| (row, Reason::of(row)));
        match column {
            Column::NeedsYou => returning.needs_you.0.extend(members),
            Column::Review | Column::Idle => returning.pick_up.0.extend(members),
            Column::Working => {}
        }
    }
    for (list, total) in [&mut returning.needs_you, &mut returning.pick_up] {
        list.sort_by_key(|(row, _)| std::cmp::Reverse(row.updated_at));
        *total = list.len();
        list.truncate(CARD_ROWS);
    }
    returning
}

/// The agents a machine without any is offered the install commands of: three
/// are a choice, all of them a table.
const SUGGESTED: [&str; 3] = ["claude", "codex", "opencode"];

/// The agent Ginka ships with: always there, and signed in with an API key.
const BUILT_IN: &str = "ginka";

/// What still stands between a first run and a first prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupStep {
    /// None of the agents Ginka drives is installed on this machine.
    InstallAgent {
        /// What the agents are called, in offering order.
        agents: Vec<String>,
        /// What installs the first few of them: `(name, command)`.
        commands: Vec<(String, String)>,
        /// Whether Ginka's own agent is here and only needs a key.
        built_in: bool,
    },
    /// Agents are installed but none is signed in: these ones say so.
    SignIn {
        /// `(driver id, display name)` of each one signed out.
        agents: Vec<(String, String)>,
        /// Whether Ginka's own agent is here and only needs a key.
        built_in: bool,
    },
    /// No project is registered yet.
    AddProject,
}

/// The steps still to take, in order: an agent that can run, then a project
/// to run it in. Empty once both are there — the home screen is then only
/// the question and the starters. Agents not yet probed say nothing, so the
/// card does not flash up on every launch.
pub fn setup_steps(agents: &[AgentStatus], projects: usize) -> Vec<SetupStep> {
    let mut steps = Vec::new();
    if !agents.is_empty() && !agents.iter().any(AgentStatus::is_ready) {
        let signed_out: Vec<(String, String)> = agents
            .iter()
            .filter(|agent| agent.id != BUILT_IN)
            .filter(|agent| agent.installed && agent.authenticated == Some(false))
            .map(|agent| (agent.id.clone(), agent.display_name.clone()))
            .collect();
        let built_in = agents
            .iter()
            .any(|agent| agent.id == BUILT_IN && agent.installed);
        steps.push(if signed_out.is_empty() {
            SetupStep::InstallAgent {
                agents: agents
                    .iter()
                    .filter(|agent| agent.id != BUILT_IN)
                    .map(|agent| agent.display_name.clone())
                    .collect(),
                commands: agents
                    .iter()
                    .filter(|agent| SUGGESTED.contains(&agent.id.as_str()))
                    .filter_map(|agent| Some((agent.display_name.clone(), agent.install.clone()?)))
                    .collect(),
                built_in,
            }
        } else {
            SetupStep::SignIn {
                agents: signed_out,
                built_in,
            }
        });
    }
    if projects == 0 {
        steps.push(SetupStep::AddProject);
    }
    steps
}

/// The four starters, in the order they are drawn.
///
/// Explore, build, review, fix: the four things a coding agent is asked for
/// first, and between them they say what this window is for to a reader who
/// has never used it.
pub fn starters() -> Vec<Starter> {
    // Keys are literals rather than built from `id`: `t!` checks them against
    // `locales/app.yml` at compile time, and a key assembled at run time is
    // one a missing translation only reports in a running window.
    vec![
        Starter {
            id: "explore",
            icon: icon::COMPASS,
            label: rust_i18n::t!("home.starter.explore").to_string().into(),
            prompt: rust_i18n::t!("home.starter.explore.prompt")
                .to_string()
                .into(),
        },
        Starter {
            id: "build",
            icon: icon::HAMMER,
            label: rust_i18n::t!("home.starter.build").to_string().into(),
            prompt: rust_i18n::t!("home.starter.build.prompt")
                .to_string()
                .into(),
        },
        Starter {
            id: "review",
            icon: icon::LIST_CHECK,
            label: rust_i18n::t!("home.starter.review").to_string().into(),
            prompt: rust_i18n::t!("home.starter.review.prompt")
                .to_string()
                .into(),
        },
        Starter {
            id: "fix",
            icon: icon::BUG,
            label: rust_i18n::t!("home.starter.fix").to_string().into(),
            prompt: rust_i18n::t!("home.starter.fix.prompt").to_string().into(),
        },
    ]
}

/// What the home screen asks.
///
/// With a project chosen it says so, because "what shall we build" and "what
/// shall we build *in totoro*" are different questions and the second is the
/// one the window is about to act on. Without one it stays general: a chat
/// with no project is a real thing here (it runs in a scratch worktree), not a
/// state to apologise for.
pub fn greeting(project: Option<&str>) -> String {
    match project {
        Some(project) => rust_i18n::t!("home.greeting.project", project = project).to_string(),
        None => rust_i18n::t!("home.greeting").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, state: Option<SessionState>, updated_at: i64) -> SessionRow {
        let mut row = SessionRow::samples().remove(0);
        row.workspace = ginka_protocol::WorkspaceId(format!("comet/{name}"));
        row.title = name.to_string().into();
        row.session = state.map(|_| ginka_protocol::SessionId(name.into()));
        row.session_state = state;
        row.updated_at = Some(updated_at);
        row.archived = false;
        row.queued = 0;
        row.status = Default::default();
        row
    }

    #[test]
    fn the_home_screen_returns_to_what_waits_and_what_finished_last() {
        let mut rows = vec![
            row("asked", Some(SessionState::AwaitingInput), 1),
            row("failed", Some(SessionState::Failed), 9),
            row("running", Some(SessionState::Running), 8),
            row("old", Some(SessionState::Finished), 2),
            row("changes", Some(SessionState::Finished), 7),
            row("untouched", None, 10),
            row("put-away", Some(SessionState::Finished), 11),
        ];
        rows[4].status.dirty = true;
        rows[6].archived = true;
        let returning = returning(&rows);
        let named = |list: &[(&SessionRow, Reason)]| {
            list.iter()
                .map(|(row, reason)| (row.title.to_string(), *reason))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            named(&returning.needs_you.0),
            [
                ("failed".into(), Reason::Failed),
                ("asked".into(), Reason::Asked)
            ]
        );
        assert_eq!(
            named(&returning.pick_up.0),
            [
                ("changes".into(), Reason::Review),
                ("old".into(), Reason::Done)
            ]
        );
        assert!(!returning.is_empty());
    }

    #[test]
    fn a_card_names_a_handful_and_counts_the_rest() {
        let rows: Vec<_> = (0..7)
            .map(|n| row(&format!("t{n}"), Some(SessionState::Finished), n))
            .collect();
        let (listed, total) = returning(&rows).pick_up;
        assert_eq!((listed.len(), total), (CARD_ROWS, 7));
        assert_eq!(listed[0].0.title, "t6");
        assert!(returning(&[row("untouched", None, 1)]).is_empty());
    }

    #[test]
    fn every_starter_carries_a_prompt_and_a_mark() {
        let starters = starters();
        assert_eq!(starters.len(), 4);
        for starter in &starters {
            assert!(!starter.label.is_empty(), "{} has no label", starter.id);
            assert!(
                !starter.prompt.is_empty(),
                "{} would fill the composer with nothing",
                starter.id
            );
            assert!(starter.icon.ends_with(".svg"));
        }
    }

    #[test]
    fn the_greeting_names_the_project_the_answer_would_run_in() {
        assert!(greeting(Some("totoro")).contains("totoro"));
        assert!(!greeting(None).contains("totoro"));
    }

    #[test]
    fn the_home_screen_speaks_the_user_s_language() {
        // The locale is one global for the process, so this test puts it back.
        ginka_core::i18n::apply("ja");
        let japanese = greeting(None);
        let starters = starters();
        ginka_core::i18n::apply("en");
        assert_ne!(japanese, greeting(None));
        assert_ne!(starters[0].label, self::starters()[0].label);
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    fn agent(id: &str, installed: bool, authenticated: Option<bool>) -> AgentStatus {
        AgentStatus {
            takes_unlisted_models: false,
            install: (id != "qwen").then(|| format!("npm install -g {id}")),
            id: id.into(),
            display_name: id.to_uppercase(),
            program: id.into(),
            installed,
            version: None,
            authenticated,
            detail: None,
            models: Vec::new(),
        }
    }

    #[test]
    fn nothing_is_asked_before_the_agents_are_known() {
        assert_eq!(setup_steps(&[], 1), []);
        assert_eq!(setup_steps(&[], 0), [SetupStep::AddProject]);
    }

    #[test]
    fn with_nothing_installed_the_first_step_is_an_agent() {
        let agents = [
            agent("claude", false, None),
            agent("codex", false, None),
            agent("qwen", false, None),
        ];
        assert_eq!(
            setup_steps(&agents, 0),
            [
                SetupStep::InstallAgent {
                    agents: vec!["CLAUDE".into(), "CODEX".into(), "QWEN".into()],
                    commands: vec![
                        ("CLAUDE".into(), "npm install -g claude".into()),
                        ("CODEX".into(), "npm install -g codex".into()),
                    ],
                    built_in: false,
                },
                SetupStep::AddProject
            ]
        );
    }

    #[test]
    fn the_agent_that_ships_with_ginka_is_a_way_in_and_not_one_to_install() {
        let agents = [
            agent("codex", false, None),
            agent("ginka", true, Some(false)),
        ];
        assert_eq!(
            setup_steps(&agents, 1),
            [SetupStep::InstallAgent {
                agents: vec!["CODEX".into()],
                commands: vec![("CODEX".into(), "npm install -g codex".into())],
                built_in: true,
            }]
        );
        let agents = [
            agent("codex", true, Some(false)),
            agent("ginka", true, Some(false)),
        ];
        assert_eq!(
            setup_steps(&agents, 1),
            [SetupStep::SignIn {
                agents: vec![("codex".into(), "CODEX".into())],
                built_in: true,
            }]
        );
        assert_eq!(setup_steps(&[agent("ginka", true, Some(true))], 1), []);
    }

    #[test]
    fn installed_but_signed_out_asks_for_a_sign_in_to_those_only() {
        let agents = [
            agent("claude", true, Some(false)),
            agent("codex", false, None),
        ];
        assert_eq!(
            setup_steps(&agents, 1),
            [SetupStep::SignIn {
                agents: vec![("claude".into(), "CLAUDE".into())],
                built_in: false,
            }]
        );
    }

    #[test]
    fn one_ready_agent_and_a_project_is_ready() {
        let agents = [
            agent("claude", true, Some(false)),
            agent("codex", true, None),
        ];
        assert_eq!(setup_steps(&agents, 2), []);
    }
}
