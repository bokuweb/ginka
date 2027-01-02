//! What the composer offers after `/`.
//!
//! One list of everything a slash can reach: what Ginka does to the
//! conversation, what the window does at once, the user's own command files,
//! the commands the agent has for itself, and skills.

use crate::assets::icon;
use ginka_protocol::model::{CommandScope, Skill, SlashCommand};

/// A heading of the list, in the order the list shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// What a prompt can be given to work with or toward.
    Add,
    /// Commands saved as files in the project or the user's home.
    Yours,
    /// What can be done with the conversation on screen.
    Conversation,
    /// What the next turn runs with.
    Run,
    /// What the window can show.
    Open,
    /// What the conversation's agent has for itself.
    Agent,
    /// Installed skills.
    Skills,
}

impl Group {
    /// The heading, in the window's language.
    pub fn title(self) -> String {
        let key = match self {
            Self::Add => "add",
            Self::Yours => "yours",
            Self::Conversation => "conversation",
            Self::Run => "run",
            Self::Open => "open",
            Self::Agent => "agent",
            Self::Skills => "skills",
        };
        rust_i18n::t!(format!("slash.group.{key}")).to_string()
    }
}

/// A command the window carries out itself, the moment it is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Choose files for the prompt.
    Attach,
    /// Start a new conversation.
    New,
    /// Give the conversation another title.
    Rename,
    /// Find text in the conversation.
    Find,
    /// Undo the files of the last turn that can be.
    Undo,
    /// Bring in a conversation from an agent's own CLI.
    Resume,
    /// Choose the model.
    Model,
    /// Choose how hard the model thinks.
    Effort,
    /// Choose the agent of a conversation that has not started.
    Agent,
    /// Choose what the agent may touch.
    Permissions,
    /// Show the changes.
    Diff,
    /// Show the files.
    Files,
    /// Show the terminals.
    Terminal,
    /// Show the browser.
    Browser,
    /// Show what the work cost and how much each login has left.
    Usage,
    /// Show the installed skills.
    Skills,
    /// Search every conversation and file.
    Search,
    /// Open the settings.
    Settings,
}

impl Action {
    /// Every action, in the order the list shows them.
    pub const ALL: [Self; 18] = [
        Self::Attach,
        Self::New,
        Self::Rename,
        Self::Find,
        Self::Undo,
        Self::Resume,
        Self::Model,
        Self::Effort,
        Self::Agent,
        Self::Permissions,
        Self::Diff,
        Self::Files,
        Self::Terminal,
        Self::Browser,
        Self::Usage,
        Self::Skills,
        Self::Search,
        Self::Settings,
    ];

    /// What is typed after the slash.
    pub fn name(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::New => "new",
            Self::Rename => "rename",
            Self::Find => "find",
            Self::Undo => "undo",
            Self::Resume => "resume",
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Agent => "agent",
            Self::Permissions => "permissions",
            Self::Diff => "diff",
            Self::Files => "files",
            Self::Terminal => "terminal",
            Self::Browser => "browser",
            Self::Usage => "usage",
            Self::Skills => "skills",
            Self::Search => "search",
            Self::Settings => "settings",
        }
    }

    fn group(self) -> Group {
        match self {
            Self::Attach => Group::Add,
            Self::New | Self::Rename | Self::Find | Self::Undo | Self::Resume => {
                Group::Conversation
            }
            Self::Model | Self::Effort | Self::Agent | Self::Permissions => Group::Run,
            _ => Group::Open,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Attach => icon::PAPERCLIP,
            Self::New => icon::SQUARE_PEN,
            Self::Rename => "icons/a-large-small.svg",
            Self::Find | Self::Search => "icons/search.svg",
            Self::Undo => "icons/undo-2.svg",
            Self::Resume => "icons/inbox.svg",
            Self::Model => "icons/cpu.svg",
            Self::Effort | Self::Usage => icon::GAUGE,
            Self::Agent => icon::AGENT_OTHER,
            Self::Permissions => icon::LOCK,
            Self::Diff => icon::GIT_BRANCH,
            Self::Files => "icons/folder.svg",
            Self::Terminal => "icons/square-terminal.svg",
            Self::Browser => "icons/globe.svg",
            Self::Skills => "icons/book-open.svg",
            Self::Settings => "icons/settings.svg",
        }
    }

    fn offered(self, place: Place) -> bool {
        match self {
            Self::Rename | Self::Find => place.conversation,
            Self::Undo => place.undo,
            Self::Effort => place.effort,
            Self::Agent => !place.conversation,
            Self::Permissions => place.permissions,
            Self::Resume | Self::Diff | Self::Files | Self::Terminal | Self::Browser => {
                place.workspace
            }
            _ => true,
        }
    }
}

/// What the composer is over, which decides what would do anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Place {
    /// A workspace is on screen.
    pub workspace: bool,
    /// The next prompt continues a conversation that exists.
    pub conversation: bool,
    /// The chosen model has effort levels.
    pub effort: bool,
    /// What the agent may touch is the reader's to change.
    pub permissions: bool,
    /// A turn of the conversation can be undone.
    pub undo: bool,
}

/// What choosing a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Put `/name ` in the prompt, for the rest of it to be written.
    Insert(String),
    /// Send `/name`, which takes nothing more.
    Send(String),
    /// Put `$name ` in the prompt.
    Skill(String),
    /// Do it now.
    Do(Action),
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The heading it is under.
    pub group: Group,
    /// What it is called.
    pub title: String,
    /// What it does; empty when nothing says.
    pub note: String,
    /// What is typed for it, as `/goal`.
    pub typed: String,
    /// Its mark's asset; none for an agent's own, which is the agent's.
    pub icon: Option<&'static str>,
    /// It cannot be sent without something after its name.
    pub needs_more: bool,
    /// What choosing it does.
    pub pick: Pick,
}

/// Ginka's commands that act on a conversation there already is.
const NEEDS_CONVERSATION: [&str; 5] = ["side", "btw", "fork", "clear", "compact"];

/// A hint opens with what the command must have: `<objective>`, not
/// `[first message]`.
fn needs_more(command: &SlashCommand) -> bool {
    command
        .argument_hint
        .as_deref()
        .is_some_and(|hint| hint.starts_with('<'))
}

/// Everything a slash reaches from `place`, grouped and in order.
pub fn items(commands: &[SlashCommand], skills: &[Skill], place: Place) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    // In the order they are written in, which puts what starts work first.
    for (name, group, icon) in [
        ("goal", Group::Add, icon::TARGET),
        ("plan", Group::Add, icon::LIST_CHECK),
        ("review", Group::Add, "icons/eye.svg"),
        ("init", Group::Add, icon::FILE_PLUS),
        ("btw", Group::Conversation, icon::QUOTE),
        ("side", Group::Conversation, "icons/panel-right-open.svg"),
        ("fork", Group::Conversation, icon::GIT_BRANCH),
        ("compact", Group::Conversation, "icons/minimize.svg"),
        ("clear", Group::Conversation, "icons/rotate-cw.svg"),
    ] {
        let Some(command) = commands
            .iter()
            .find(|command| command.scope == CommandScope::BuiltIn && command.name == name)
        else {
            continue;
        };
        if NEEDS_CONVERSATION.contains(&name) && !place.conversation {
            continue;
        }
        items.push(Item {
            group,
            title: rust_i18n::t!(format!("composer.command.{name}.title")).to_string(),
            note: rust_i18n::t!(format!("composer.command.{name}.description")).to_string(),
            typed: format!("/{name}"),
            icon: Some(icon),
            needs_more: needs_more(command),
            pick: match command.argument_hint {
                Some(_) => Pick::Insert(name.to_owned()),
                None => Pick::Send(name.to_owned()),
            },
        });
    }
    // The user's own command of a name is the one meant by it.
    let is_file = |name: &str| {
        commands.iter().any(|command| {
            command.name == name
                && matches!(command.scope, CommandScope::Project | CommandScope::User)
        })
    };
    for action in Action::ALL {
        let name = action.name();
        if !action.offered(place) || is_file(name) {
            continue;
        }
        items.push(Item {
            group: action.group(),
            title: rust_i18n::t!(format!("slash.{name}.title")).to_string(),
            note: rust_i18n::t!(format!("slash.{name}.note")).to_string(),
            typed: format!("/{name}"),
            icon: Some(action.icon()),
            needs_more: false,
            pick: Pick::Do(action),
        });
    }
    for command in commands {
        let (group, icon) = match command.scope {
            CommandScope::BuiltIn => continue,
            CommandScope::Project | CommandScope::User => {
                (Group::Yours, Some("icons/file-text.svg"))
            }
            // Another conversation's agent, for one that has not started.
            CommandScope::Provider if !place.conversation => continue,
            CommandScope::Provider => (Group::Agent, None),
        };
        let typed = format!("/{}", command.name);
        // What an agent calls its skills is listed among the skills; what the
        // window already does is listed once.
        if group == Group::Agent
            && (items.iter().any(|item| item.typed == typed)
                || skills.iter().any(|skill| skill.name == command.name))
        {
            continue;
        }
        items.push(Item {
            group,
            title: command.name.clone(),
            note: match &command.argument_hint {
                Some(hint) => format!("{hint} · {}", command.description),
                None => command.description.clone(),
            },
            typed,
            icon,
            needs_more: needs_more(command),
            pick: Pick::Insert(command.name.clone()),
        });
    }
    items.extend(
        skills
            .iter()
            .filter(|skill| skill.enabled)
            .map(|skill| Item {
                group: Group::Skills,
                title: skill.name.clone(),
                note: skill.description.clone().unwrap_or_default(),
                typed: format!("${}", skill.name),
                icon: Some("icons/book-open.svg"),
                needs_more: true,
                pick: Pick::Skill(skill.name.clone()),
            }),
    );
    items.sort_by_key(|item| item.group);
    items
}

/// The rows `query` leaves, best first: what is typed for a row before what it
/// is called, and that before what it does. Everything when nothing is typed.
pub fn matching(items: &[Item], query: &str) -> Vec<Item> {
    let query = query.trim().to_lowercase();
    let rank = |item: &Item| {
        let typed = item.typed[1..].to_lowercase();
        if typed == query {
            Some(0)
        } else if typed.starts_with(&query) {
            Some(1)
        } else if item.title.to_lowercase().starts_with(&query) {
            Some(2)
        } else if typed.contains(&query) || item.title.to_lowercase().contains(&query) {
            Some(3)
        // A letter or two is in every description.
        } else if query.chars().count() > 2 || !query.is_ascii() {
            item.note.to_lowercase().contains(&query).then_some(4)
        } else {
            None
        }
    };
    if query.is_empty() {
        return items.to_vec();
    }
    let mut ranked: Vec<(u8, &Item)> = items
        .iter()
        .filter_map(|item| Some((rank(item)?, item)))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, item)| item.clone()).collect()
}

/// Whether the heading of row `at` is drawn over it: where a group starts, in
/// the whole list. What a query leaves is ordered by match, not by group.
pub fn heads(items: &[Item], at: usize, query: &str) -> bool {
    query.is_empty() && (at == 0 || items[at - 1].group != items[at].group)
}

/// Where row `at` is among the list's children, headings included; the first
/// row answers its heading, so that is scrolled to as well.
pub fn child_index(items: &[Item], at: usize, query: &str) -> usize {
    if at == 0 {
        return 0;
    }
    at + (0..=at.min(items.len().saturating_sub(1)))
        .filter(|row| heads(items, *row, query))
        .count()
}

/// The action a whole prompt names: `/model` sent with the list put away.
pub fn action_named(text: &str, items: &[Item]) -> Option<Action> {
    let text = text.trim();
    items.iter().find_map(|item| match item.pick {
        Pick::Do(action) if item.typed == text => Some(action),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, scope: CommandScope) -> SlashCommand {
        SlashCommand {
            name: name.into(),
            description: format!("what {name} does"),
            scope,
            argument_hint: (name != "compact").then(|| "[x]".into()),
        }
    }

    fn skill(name: &str) -> Skill {
        Skill {
            name: name.into(),
            description: None,
            enabled: true,
            installs: Vec::new(),
        }
    }

    const CONVERSATION: Place = Place {
        workspace: true,
        conversation: true,
        effort: true,
        permissions: true,
        undo: true,
    };

    fn typed(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.typed.as_str()).collect()
    }

    #[test]
    fn every_action_has_a_title_and_a_note_in_each_language() {
        for locale in ["en", "ja"] {
            for action in Action::ALL {
                for part in ["title", "note"] {
                    let key = format!("slash.{}.{part}", action.name());
                    assert_ne!(rust_i18n::t!(&key, locale = locale), key, "{locale}");
                }
            }
        }
    }

    #[test]
    fn groups_stay_together_and_head_once() {
        let commands = [
            command("goal", CommandScope::BuiltIn),
            command("compact", CommandScope::BuiltIn),
            command("deploy", CommandScope::Project),
            command("context", CommandScope::Provider),
        ];
        let items = items(&commands, &[skill("pdf")], CONVERSATION);
        assert!(items.is_sorted_by_key(|item| item.group));
        assert_eq!(typed(&items)[..2], ["/goal", "/attach"]);
        assert_eq!(items.last().unwrap().pick, Pick::Skill("pdf".into()));
        let headings = (0..items.len()).filter(|at| heads(&items, *at, "")).count();
        assert_eq!(headings, 7);
        // Past the first group's heading and its own.
        assert_eq!(child_index(&items, 0, ""), 0);
        assert_eq!(child_index(&items, 1, ""), 2);
        assert_eq!(child_index(&items, 2, ""), 4);
        assert_eq!(child_index(&items, 2, "x"), 2);
        let compact = items.iter().find(|item| item.typed == "/compact").unwrap();
        assert_eq!(compact.pick, Pick::Send("compact".into()));
    }

    #[test]
    fn only_what_would_do_something_is_offered() {
        let commands = [
            command("goal", CommandScope::BuiltIn),
            command("fork", CommandScope::BuiltIn),
            command("context", CommandScope::Provider),
        ];
        let home = items(&commands, &[], Place::default());
        let home = typed(&home);
        for there in ["/goal", "/attach", "/model", "/agent", "/settings"] {
            assert!(home.contains(&there), "{there}");
        }
        for absent in ["/fork", "/context", "/diff", "/undo", "/rename", "/effort"] {
            assert!(!home.contains(&absent), "{absent}");
        }
        let there = items(&commands, &[], CONVERSATION);
        assert!(!typed(&there).contains(&"/agent"));
        assert!(typed(&there).contains(&"/context"));
    }

    #[test]
    fn a_name_is_listed_once_and_the_users_file_has_it() {
        let commands = [
            command("diff", CommandScope::Project),
            command("usage", CommandScope::Provider),
            command("pdf", CommandScope::Provider),
        ];
        let items = items(&commands, &[skill("pdf")], CONVERSATION);
        let of = |name: &str| {
            let found: Vec<_> = items
                .iter()
                .filter(|item| item.typed[1..] == *name)
                .collect();
            assert_eq!(found.len(), 1, "{name}");
            found[0].group
        };
        assert_eq!(of("diff"), Group::Yours);
        assert_eq!(of("usage"), Group::Open);
        assert_eq!(of("pdf"), Group::Skills);
        assert_eq!(action_named("/diff", &items), None);
        assert_eq!(action_named("/usage ", &items), Some(Action::Usage));
        assert_eq!(action_named("/usage of memory", &items), None);
    }

    #[test]
    fn what_is_typed_for_a_row_outranks_what_it_says() {
        let commands = [
            command("deploy", CommandScope::Project),
            command("frontend/deploy", CommandScope::Project),
        ];
        let all = items(&commands, &[], CONVERSATION);
        assert_eq!(
            typed(&matching(&all, "deploy"))[..2],
            ["/deploy", "/frontend/deploy"]
        );
        assert_eq!(typed(&matching(&all, "mod"))[0], "/model");
        assert_eq!(matching(&all, ""), all);
        assert!(matching(&all, "zzz").is_empty());
    }
}
