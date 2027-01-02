//! Calling a skill from a prompt, by `$name`.
//!
//! An agent that finds a skill by itself is left to load it its own way
//! ([`AgentDriver::skill_call`]). For any other — the skill is installed for
//! another ecosystem, or the agent has no way to be told — the instructions
//! go with the prompt, so a skill works with every agent. Only the agent sees
//! them: the transcript keeps what was typed. Files of the workspace's other
//! repositories are filled in at the same point ([`crate::file_mentions`]), and
//! named models explained ([`crate::model_mentions`]).

use crate::driver::AgentDriver;
use crate::skills::{self, Skill, SkillInstall, SkillRoot, SkillScope};
use std::ops::Range;
use std::path::PathBuf;

/// The most of one skill's instructions sent with a prompt. A longer one is
/// cut, and the agent told where the whole is.
const BODY_CAP: usize = 64 * 1024;

/// Where the skills a session's prompts can call are looked for, and what
/// else a prompt can name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCalls {
    /// The worktree's directories and the user's.
    pub roots: Vec<SkillRoot>,
    /// The directory of the login the agent runs on, when it is not the
    /// vendor's own: what the agent finds there is what counts.
    pub login_home: Option<PathBuf>,
    /// The conversations it can cite; none for one a chat channel writes to,
    /// whose people may not read them all.
    pub citations: Option<crate::citations::Citations>,
    /// The workspace's other repositories by name, and where each is.
    pub repositories: Vec<(String, PathBuf)>,
}

impl SkillCalls {
    /// `prompt` as `driver` is to get it. `opening` says it is the first
    /// thing in the message, where some agents take a call.
    ///
    /// A `$word` that names no enabled skill is left as it is: prompts are
    /// full of shell variables and prices.
    pub fn resolve(&self, driver: &dyn AgentDriver, prompt: &str, opening: bool) -> String {
        // Last, so that nothing in a cited conversation is read as a call.
        let cited = self
            .citations
            .as_ref()
            .map(|citations| citations.cited(prompt))
            .unwrap_or_default();
        self.resolve_calls(driver, prompt, opening)
            + &crate::model_mentions::explained(prompt)
            + &cited
    }

    fn resolve_calls(&self, driver: &dyn AgentDriver, prompt: &str, opening: bool) -> String {
        let prompt = &crate::file_mentions::expand(prompt, &self.repositories);
        let mentions = mentions(prompt);
        if mentions.is_empty() || self.roots.is_empty() {
            return prompt.to_string();
        }
        let catalog = match skills::discover(&self.roots) {
            Ok(catalog) => catalog,
            Err(error) => {
                tracing::warn!(%error, "could not read the skills a prompt may call");
                return prompt.to_string();
            }
        };
        let mut sent = prompt.to_string();
        let mut carried = String::new();
        let mut seen = Vec::new();
        for (range, name) in mentions {
            if seen.contains(&name) {
                continue;
            }
            seen.push(name);
            let Some(skill) = catalog
                .skills
                .iter()
                .find(|skill| skill.name == name && skill.enabled)
            else {
                continue;
            };
            let at_start = opening && prompt[..range.start].trim().is_empty();
            if self.found_by(driver, skill)
                && let Some(called) = driver.skill_call(&sent, name, at_start)
            {
                sent = called;
                continue;
            }
            if let Some(text) = carry(skill) {
                carried.push_str(&text);
            }
        }
        if !carried.is_empty() {
            sent.push_str(
                "\n\n---\n\nThe skills called above with `$name`. Follow their instructions; \
                 files they mention are in each one's directory.\n",
            );
            sent.push_str(&carried);
        }
        sent
    }

    /// Whether the agent finds exactly one copy of `skill` itself. With two it
    /// may take neither, so then it is sent the one Ginka picked.
    fn found_by(&self, driver: &dyn AgentDriver, skill: &Skill) -> bool {
        let home = driver.shared_state().map(|state| state.default_dir);
        let found = skill.installs.iter().filter(|install| {
            let Some(root) = install.directory.parent() else {
                return false;
            };
            let Some(own) = driver.skill_roots().iter().find(|own| root.ends_with(own)) else {
                return false;
            };
            match &self.login_home {
                // A login of its own reads its own directory in place of the
                // vendor's; whatever else the agent reads stays where it is.
                Some(login)
                    if install.scope == SkillScope::User
                        && home.is_some_and(|home| own.starts_with(&format!("{home}/"))) =>
                {
                    install.directory.file_name().is_some_and(|name| {
                        login
                            .join("skills")
                            .join(name)
                            .join(skills::SKILL_FILE)
                            .is_file()
                    })
                }
                _ => true,
            }
        });
        found.count() == 1
    }
}

/// The skills a prompt can call that match `query`, best first: by the start
/// of the name, then anywhere in it, then by the description.
pub fn callable(skills: &[Skill], query: &str) -> Vec<Skill> {
    let query = query.trim().to_lowercase();
    let mut ranked: Vec<(u8, &Skill)> = skills
        .iter()
        .filter(|skill| skill.enabled && is_callable(&skill.name))
        .filter_map(|skill| {
            let name = skill.name.to_lowercase();
            let described = skill
                .description
                .as_ref()
                .is_some_and(|text| text.to_lowercase().contains(&query));
            let rank = match () {
                _ if name.starts_with(&query) => 0,
                _ if name.contains(&query) => 1,
                _ if described => 2,
                _ => return None,
            };
            Some((rank, skill))
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, skill)| skill.clone()).collect()
}

/// Whether `$name` reads back as `name`.
fn is_callable(name: &str) -> bool {
    matches!(mentions(&format!("${name}")).as_slice(), [(_, found)] if *found == name)
}

/// Each `$name` that starts a word, where it is and what it names.
fn mentions(prompt: &str) -> Vec<(Range<usize>, &str)> {
    let mut found = Vec::new();
    for (at, _) in prompt.match_indices('$') {
        let starts_a_word = prompt[..at]
            .chars()
            .next_back()
            .is_none_or(|before| before.is_whitespace() || "([{\"'「（、。".contains(before));
        if !starts_a_word {
            continue;
        }
        let rest = &prompt[at + 1..];
        let end = rest
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')))
            .unwrap_or(rest.len());
        // The full stop after it belongs to the sentence.
        let name = rest[..end].trim_end_matches(['.', ':']);
        if !name.is_empty() {
            found.push((at..at + 1 + name.len(), name));
        }
    }
    found
}

/// A skill's instructions, for a prompt to carry. The project's own copy
/// before the user's.
fn carry(skill: &Skill) -> Option<String> {
    let install: &SkillInstall = skill
        .installs
        .iter()
        .filter(|install| install.enabled)
        .min_by_key(|install| install.scope != SkillScope::Project)?;
    let path = skills::enabled_path(install);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "could not read a called skill");
            return None;
        }
    };
    let body = without_front_matter(&text).trim();
    let cut = body.floor_char_boundary(BODY_CAP);
    let rest = if cut < body.len() {
        format!("\n\n[Cut here. The rest is in {}]", path.display())
    } else {
        String::new()
    };
    Some(format!(
        "\n<skill name=\"{}\" directory=\"{}\">\n{}{rest}\n</skill>\n",
        skill.name,
        install.directory.display(),
        &body[..cut],
    ))
}

/// A skill file without the block that describes it.
fn without_front_matter(text: &str) -> &str {
    text.strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .map_or(text, |(_, body)| {
            body.split_once('\n').map_or("", |(_, body)| body)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ClaudeDriver, acp::AcpDriver, codex::CodexDriver};
    use std::path::Path;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        worktree: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            Self {
                home: dir.path().join("home"),
                worktree: dir.path().join("worktree"),
                _dir: dir,
            }
        }

        fn calls(&self) -> SkillCalls {
            SkillCalls {
                roots: skills::default_roots(
                    Some(&self.home),
                    &[("demo".into(), self.worktree.clone())],
                ),
                login_home: None,
                citations: None,
                repositories: Vec::new(),
            }
        }
    }

    fn install(root: &Path, name: &str, body: &str) {
        skills::create(root, name, "What it is for", body).unwrap();
    }

    #[test]
    fn an_agent_is_left_to_load_a_skill_it_finds_itself() {
        let fixture = Fixture::new();
        install(&fixture.home.join(".claude/skills"), "ship", "Ship it.");
        install(&fixture.home.join(".agents/skills"), "lint", "Lint it.");
        let calls = fixture.calls();

        let claude = ClaudeDriver::default();
        assert_eq!(
            calls.resolve(&claude, "$ship to staging", true),
            "/ship to staging"
        );
        let codex = CodexDriver::default();
        assert_eq!(
            calls.resolve(&codex, "then $lint. all", false),
            "then $lint. all"
        );
    }

    #[test]
    fn a_named_model_is_explained_after_the_prompt() {
        let prompt = "Have @\"model:codex/gpt-5.5\" review this";
        let sent = Fixture::new()
            .calls()
            .resolve(&ClaudeDriver::default(), prompt, true);
        assert!(sent.starts_with(prompt), "{sent}");
        assert!(sent.contains("agent `codex`, model `gpt-5.5`"), "{sent}");
    }

    #[test]
    fn a_skill_the_agent_cannot_be_told_to_load_goes_with_the_prompt() {
        let fixture = Fixture::new();
        install(&fixture.home.join(".claude/skills"), "ship", "Ship it.");
        let calls = fixture.calls();
        let claude = ClaudeDriver::default();
        let codex = CodexDriver::default();
        let gemini = AcpDriver::gemini();
        let sent = [
            // Claude takes a call only at the very start.
            calls.resolve(&claude, "please $ship", true),
            calls.resolve(&claude, "$ship", false),
            // Installed for another ecosystem.
            calls.resolve(&codex, "$ship", true),
            calls.resolve(&gemini, "$ship", true),
        ];
        for text in sent {
            assert!(text.contains("\nShip it.\n</skill>"), "{text}");
            assert!(text.contains(".claude/skills/ship\""), "{text}");
            assert!(!text.contains("What it is for"), "{text}");
        }
    }

    #[test]
    fn several_skills_can_be_called_and_each_is_carried_once() {
        let fixture = Fixture::new();
        for name in ["one", "two"] {
            install(&fixture.home.join(".claude/skills"), name, "Body.");
        }
        let text = fixture
            .calls()
            .resolve(&AcpDriver::gemini(), "$one, $two and $one", true);
        assert_eq!(text.matches("<skill name=").count(), 2);
    }

    #[test]
    fn what_names_no_enabled_skill_is_left_alone() {
        let fixture = Fixture::new();
        let root = fixture.home.join(".claude/skills");
        install(&root, "off", "Hidden.");
        let calls = fixture.calls();
        let catalog = skills::discover(&calls.roots).unwrap();
        skills::set_enabled(&catalog.skills[0], false).unwrap();
        for prompt in ["echo $HOME costs $5", "$off now", "a$off", "$"] {
            assert_eq!(
                calls.resolve(&ClaudeDriver::default(), prompt, true),
                prompt
            );
        }
    }

    #[test]
    fn the_projects_copy_is_the_one_carried() {
        let fixture = Fixture::new();
        install(&fixture.home.join(".claude/skills"), "ship", "Mine.");
        install(&fixture.worktree.join(".claude/skills"), "ship", "Ours.");
        let text = fixture
            .calls()
            .resolve(&ClaudeDriver::default(), "$ship", true);
        assert!(text.contains("Ours.") && !text.contains("Mine."), "{text}");
    }

    #[test]
    fn a_login_that_does_not_have_the_skill_is_sent_it() {
        let fixture = Fixture::new();
        install(&fixture.home.join(".claude/skills"), "ship", "Ship it.");
        let login = fixture.home.join("work");
        let mut calls = fixture.calls();
        calls.login_home = Some(login.clone());
        let claude = ClaudeDriver::default();
        assert!(calls.resolve(&claude, "$ship", true).contains("Ship it."));
        install(&login.join("skills"), "ship", "Ship it.");
        assert_eq!(calls.resolve(&claude, "$ship", true), "/ship");
    }

    #[test]
    fn an_overlong_skill_says_where_the_rest_is() {
        let fixture = Fixture::new();
        // Written by hand: what Ginka itself creates is held to less.
        let directory = fixture.home.join(".claude/skills/long");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), "あ".repeat(BODY_CAP)).unwrap();
        let text = fixture.calls().resolve(&AcpDriver::gemini(), "$long", true);
        assert!(text.len() < BODY_CAP + 1_000);
        assert!(text.contains("[Cut here. The rest is in "));
    }

    #[test]
    fn the_menu_offers_enabled_skills_by_name_before_description() {
        let skill = |name: &str, description: &str, enabled| Skill {
            name: name.into(),
            description: Some(description.into()),
            enabled,
            installs: Vec::new(),
        };
        let all = [
            skill("deploy", "Put a release out", true),
            skill("notes", "Write release notes", true),
            skill("pre-release", "Check first", true),
            skill("release", "Cut one", true),
            skill("release-old", "Cut one", false),
            skill("release it", "Cannot be typed as one word", true),
        ];
        let names = |query| {
            callable(&all, query)
                .into_iter()
                .map(|skill| skill.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("Rel"), ["release", "pre-release", "deploy", "notes"]);
        assert_eq!(names("").len(), 4);
        assert!(names("zzz").is_empty());
    }
}
