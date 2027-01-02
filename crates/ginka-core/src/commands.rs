//! The commands a workspace offers after `/`.
//!
//! Ginka's conversation commands take priority. Additional commands are read
//! from `.claude/commands/**.md` in the project and under the user's home. A
//! file's name is the command and its frontmatter says what it does. `/review`
//! and `/init` are only prompts of Ginka's, so a file of that name replaces
//! them. An agent that does not read those files is handed what they say
//! ([`expand`]), and the ones an agent reports for itself are listed last.

use ginka_protocol::model::{CommandScope, SlashCommand};
use std::path::{Path, PathBuf};

/// How deep a command directory is walked.
///
/// `commands/frontend/fix.md` is `/frontend/fix`; past a few levels it is a
/// directory tree, not a menu.
const MAX_DEPTH: usize = 3;

/// The commands of Ginka's that a command file of the same name replaces.
pub const REPLACEABLE: [&str; 2] = ["review", "init"];

/// Ginka's own commands, which need no workspace to be listed.
pub fn built_in() -> Vec<SlashCommand> {
    [
        (
            "goal",
            "Work until an objective is met; /goal pause, resume or done",
            "<objective|done>",
        ),
        ("side", "Start a connected side conversation", "[question]"),
        (
            "btw",
            "Ask a brief read-only question in a separate conversation",
            "<question>",
        ),
        (
            "plan",
            "Run this turn read-only and ask for a plan; the next turn runs as before",
            "<what to plan>",
        ),
        (
            "fork",
            "Carry this conversation on in a new one, leaving this one as it is",
            "[first message]",
        ),
        (
            "clear",
            "Start the agent afresh here; what was said stays readable",
            "[first message]",
        ),
        (
            "review",
            "Review the uncommitted changes, or what you name, without changing anything",
            "[what to review]",
        ),
        (
            "init",
            "Write or improve AGENTS.md, the instructions agents read here",
            "[what to cover]",
        ),
        (
            "compact",
            "Summarize the agent's context to make room in it",
            "",
        ),
    ]
    .into_iter()
    .map(|(name, description, hint)| SlashCommand {
        name: name.to_owned(),
        description: description.to_owned(),
        scope: CommandScope::BuiltIn,
        argument_hint: (!hint.is_empty()).then(|| hint.to_owned()),
    })
    .collect()
}

/// Every command a workspace offers, by name.
///
/// Built-ins shadow command files, except the [`REPLACEABLE`] ones, and a
/// project file shadows a user file of the same name.
pub fn discover(worktree: &Path, home: Option<&Path>) -> Vec<SlashCommand> {
    let mut found = built_in();
    collect(
        &worktree.join(".claude").join("commands"),
        CommandScope::Project,
        &mut found,
    );
    if let Some(home) = home {
        collect(
            &home.join(".claude").join("commands"),
            CommandScope::User,
            &mut found,
        );
    }

    // Built-in before project before user; the first of each name wins.
    found.sort_by(|left, right| {
        let rank = |command: &SlashCommand| {
            let replaceable = command.scope == CommandScope::BuiltIn
                && REPLACEABLE.contains(&command.name.as_str());
            (replaceable, command.scope)
        };
        left.name
            .cmp(&right.name)
            .then_with(|| rank(left).cmp(&rank(right)))
    });
    found.dedup_by(|later, kept| later.name == kept.name);
    found
}

/// Add the commands an agent reported for itself to those already `found`,
/// which win over one of the same name.
pub fn with_reported(mut found: Vec<SlashCommand>, reported: &[String]) -> Vec<SlashCommand> {
    for name in reported {
        let name = name.trim_start_matches('/');
        if name.is_empty() || found.iter().any(|command| command.name == name) {
            continue;
        }
        found.push(SlashCommand {
            name: name.to_owned(),
            description: String::new(),
            scope: CommandScope::Provider,
            argument_hint: None,
        });
    }
    found.sort_by(|left, right| left.name.cmp(&right.name));
    found
}

/// The name of the command `text` runs, when it opens with one.
pub fn name_of(text: &str) -> Option<&str> {
    let name = text.trim_start().strip_prefix('/')?;
    let name = name.split(char::is_whitespace).next()?;
    (!name.is_empty()).then_some(name)
}

/// The command file `text` runs: the project's before the user's.
pub fn file_of(worktree: &Path, home: Option<&Path>, text: &str) -> Option<PathBuf> {
    let name = name_of(text)?;
    let named = Path::new(name);
    // A name is a path below a command directory, never one that leaves it.
    if !named
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    roots(worktree, home)
        .into_iter()
        .map(|root| root.join(format!("{name}.md")))
        .find(|path| path.is_file())
}

/// What the command file `text` runs says, with the arguments in their place:
/// for an agent that does not read command files itself.
pub fn expand(worktree: &Path, home: Option<&Path>, text: &str) -> Option<String> {
    let path = file_of(worktree, home, text)?;
    let file = std::fs::read_to_string(path).ok()?;
    let arguments = text
        .trim()
        .split_once(char::is_whitespace)
        .map(|(_, rest)| rest.trim())
        .unwrap_or_default();
    Some(filled(body_of(&file).trim(), arguments))
}

/// A command file without its frontmatter.
fn body_of(file: &str) -> &str {
    file.strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .and_then(|(_, rest)| rest.split_once('\n'))
        .map_or(file, |(_, body)| body)
}

/// `body` with `$ARGUMENTS` and `$1` to `$9` replaced in one pass, so what an
/// argument says is never itself replaced. A body that names none of them is
/// told its arguments at the end.
fn filled(body: &str, arguments: &str) -> String {
    let words: Vec<&str> = arguments.split_whitespace().collect();
    let mut out = String::with_capacity(body.len() + arguments.len());
    let mut rest = body;
    let mut placed = false;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(tail) = after.strip_prefix("ARGUMENTS") {
            out.push_str(arguments);
            rest = tail;
            placed = true;
        } else if digits == 1 && !after.starts_with('0') {
            let nth = usize::from(after.as_bytes()[0] - b'1');
            out.push_str(words.get(nth).copied().unwrap_or_default());
            rest = &after[1..];
            placed = true;
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    if !placed && !arguments.is_empty() {
        out.push_str("\n\nArguments: ");
        out.push_str(arguments);
    }
    out
}

/// The commands matching `query`, best first.
///
/// A plain prefix match rather than the fuzzy matcher used for files: a command
/// list is short and typed from the front, and `/t` offering `/frontend/fix`
/// because it contains a `t` is a menu that fights the user.
pub fn search(commands: &[SlashCommand], query: &str) -> Vec<SlashCommand> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return commands.to_vec();
    }
    let mut matched: Vec<SlashCommand> = commands
        .iter()
        .filter(|command| command.name.to_lowercase().contains(&query))
        .cloned()
        .collect();
    // What starts with what was typed comes first; the rest are still offered,
    // because `/fix` should find `frontend/fix`.
    matched.sort_by_key(|command| !command.name.to_lowercase().starts_with(&query));
    matched
}

/// Walk one command directory.
fn collect(root: &Path, scope: CommandScope, into: &mut Vec<SlashCommand>) {
    walk(root, root, scope, 0, into);
}

fn walk(root: &Path, at: &Path, scope: CommandScope, depth: usize, into: &mut Vec<SlashCommand>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(at) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, scope, depth + 1, into);
            continue;
        }
        if path.extension().and_then(|extension| extension.to_str()) != Some("md") {
            continue;
        }
        if let Some(command) = read(root, &path, scope) {
            into.push(command);
        }
    }
}

/// Read one command file.
fn read(root: &Path, path: &Path, scope: CommandScope) -> Option<SlashCommand> {
    let name = path
        .strip_prefix(root)
        .ok()?
        .with_extension("")
        .to_string_lossy()
        .replace('\\', "/");
    if name.is_empty() {
        return None;
    }
    let body = std::fs::read_to_string(path).ok()?;
    let (description, argument_hint) = describe(&body);
    Some(SlashCommand {
        name,
        description,
        scope,
        argument_hint,
    })
}

/// What a command file says about itself.
///
/// The frontmatter's `description` and `argument-hint` where there is one,
/// falling back to the first heading or line of prose — a command with no
/// description at all is still worth offering, just with nothing beside it.
fn describe(body: &str) -> (String, Option<String>) {
    let mut description = None;
    let mut hint = None;

    if let Some(rest) = body.strip_prefix("---")
        && let Some((frontmatter, _)) = rest.split_once("\n---")
    {
        {
            for line in frontmatter.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim().trim_matches(['"', '\'']).to_string();
                match key.trim() {
                    "description" => description = Some(value),
                    "argument-hint" | "argument_hint" => hint = Some(value),
                    _ => {}
                }
            }
        }
    }

    let description = description.unwrap_or_else(|| {
        body.lines()
            .skip_while(|line| line.starts_with("---") || line.trim().is_empty())
            .find(|line| !line.trim().is_empty())
            .map(|line| line.trim_start_matches('#').trim().to_string())
            .unwrap_or_default()
    });
    (description, hint.filter(|hint| !hint.is_empty()))
}

/// The command files this build knows where to look for.
pub fn roots(worktree: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![worktree.join(".claude").join("commands")];
    roots.extend(home.map(|home| home.join(".claude").join("commands")));
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn a_command_is_a_file_and_its_frontmatter_says_what_it_does() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        write(
            &worktree.join(".claude/commands/review.md"),
            "---\ndescription: Review the diff\nargument-hint: <path>\n---\n\nDo the thing.\n",
        );

        let found = discover(&worktree, None);
        let review = found.iter().find(|c| c.name == "review").unwrap();
        assert_eq!(review.description, "Review the diff");
        assert_eq!(review.argument_hint.as_deref(), Some("<path>"));
        assert_eq!(review.scope, CommandScope::Project);
    }

    #[test]
    fn a_file_replaces_ginkas_review_but_not_its_conversation_commands() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        write(&home.join(".claude/commands/review.md"), "My review\n");
        write(&home.join(".claude/commands/fork.md"), "My fork\n");
        let found = discover(dir.path(), Some(&home));
        let scope = |name: &str| {
            let named: Vec<_> = found.iter().filter(|c| c.name == name).collect();
            assert_eq!(named.len(), 1, "{name}");
            named[0].scope
        };
        assert_eq!(scope("review"), CommandScope::User);
        assert_eq!(scope("init"), CommandScope::BuiltIn);
        assert_eq!(scope("fork"), CommandScope::BuiltIn);
    }

    #[test]
    fn an_agents_own_commands_are_added_once() {
        let found = with_reported(
            built_in(),
            &["compact".into(), "context".into(), "/usage".into()],
        );
        assert_eq!(found.iter().filter(|c| c.name == "compact").count(), 1);
        let context = found.iter().find(|c| c.name == "context").unwrap();
        assert_eq!(context.scope, CommandScope::Provider);
        assert!(found.iter().any(|c| c.name == "usage"));
    }

    #[test]
    fn a_command_file_is_filled_in_with_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join(".claude/commands/frontend/fix.md"),
            "---\ndescription: Fix\n---\n\nFix $1 for $2. All: $ARGUMENTS. $10 stays.\n",
        );
        assert_eq!(
            expand(dir.path(), None, "/frontend/fix $2 now").as_deref(),
            Some("Fix $2 for now. All: $2 now. $10 stays.")
        );
        write(&dir.path().join(".claude/commands/test.md"), "Run it\n");
        assert_eq!(
            expand(dir.path(), None, "/test fast").as_deref(),
            Some("Run it\n\nArguments: fast")
        );
        assert_eq!(expand(dir.path(), None, "/test").as_deref(), Some("Run it"));
        assert_eq!(expand(dir.path(), None, "/tests"), None);
        assert_eq!(expand(dir.path(), None, "/../commands/test"), None);
        assert_eq!(expand(dir.path(), None, "//etc/hosts"), None);
        assert_eq!(expand(dir.path(), None, "see /test"), None);
    }

    #[test]
    fn a_command_with_no_frontmatter_is_still_offered() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        write(
            &worktree.join(".claude/commands/test.md"),
            "# Run the tests\n\nand report what failed.\n",
        );
        let found = discover(&worktree, None);
        let command = found.iter().find(|c| c.name == "test").unwrap();
        assert_eq!(command.description, "Run the tests");
        assert_eq!(command.argument_hint, None);
    }

    #[test]
    fn a_command_in_a_directory_carries_the_directory_in_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        write(
            &worktree.join(".claude/commands/frontend/fix.md"),
            "Fix it\n",
        );
        assert!(
            discover(&worktree, None)
                .iter()
                .any(|c| c.name == "frontend/fix")
        );
    }

    #[test]
    fn the_users_own_commands_are_offered_too() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        let home = dir.path().join("home");
        write(
            &worktree.join(".claude/commands/project.md"),
            "In the repo\n",
        );
        write(&home.join(".claude/commands/mine.md"), "Everywhere\n");

        let found = discover(&worktree, Some(&home));
        let names: Vec<&str> = found.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "btw", "clear", "compact", "fork", "goal", "init", "mine", "plan", "project",
                "review", "side"
            ]
        );
        assert_eq!(
            found.iter().find(|c| c.name == "mine").unwrap().scope,
            CommandScope::User
        );
    }

    #[test]
    fn a_projects_command_shadows_the_users_command_of_the_same_name() {
        // The workspace's own definition is the specific one.
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        let home = dir.path().join("home");
        write(
            &worktree.join(".claude/commands/review.md"),
            "The project's review\n",
        );
        write(
            &home.join(".claude/commands/review.md"),
            "The user's review\n",
        );

        let found = discover(&worktree, Some(&home));
        let review = found.iter().find(|c| c.name == "review").unwrap();
        assert_eq!(review.scope, CommandScope::Project);
        assert_eq!(review.description, "The project's review");
    }

    #[test]
    fn a_workspace_with_no_files_still_offers_builtin_commands() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<_> = discover(&dir.path().join("nothing-here"), None)
            .into_iter()
            .map(|command| command.name)
            .collect();
        assert_eq!(
            names,
            [
                "btw", "clear", "compact", "fork", "goal", "init", "plan", "review", "side"
            ]
        );
    }

    #[test]
    fn typing_narrows_the_list_from_the_front() {
        let commands = vec![
            SlashCommand {
                name: "frontend/fix".into(),
                description: String::new(),
                scope: CommandScope::Project,
                argument_hint: None,
            },
            SlashCommand {
                name: "fix".into(),
                description: String::new(),
                scope: CommandScope::Project,
                argument_hint: None,
            },
            SlashCommand {
                name: "test".into(),
                description: String::new(),
                scope: CommandScope::Project,
                argument_hint: None,
            },
        ];

        let found = search(&commands, "fix");
        assert_eq!(found[0].name, "fix", "what starts with it comes first");
        assert_eq!(
            found[1].name, "frontend/fix",
            "and the rest is still offered"
        );
        assert!(search(&commands, "zzz").is_empty());
        assert_eq!(search(&commands, "").len(), 3);
    }

    #[test]
    fn only_markdown_files_are_commands() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        write(&worktree.join(".claude/commands/real.md"), "yes\n");
        write(&worktree.join(".claude/commands/notes.txt"), "no\n");
        let found = discover(&worktree, None);
        assert!(found.iter().any(|c| c.name == "real"));
        assert!(!found.iter().any(|c| c.name == "notes"));
    }

    #[test]
    fn builtin_commands_shadow_command_files() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("repo");
        write(&worktree.join(".claude/commands/goal.md"), "Replace it\n");
        let found = discover(&worktree, None);
        let goal = found.iter().find(|c| c.name == "goal").unwrap();
        assert_eq!(goal.scope, CommandScope::BuiltIn);
    }
}
