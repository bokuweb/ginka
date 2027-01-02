//! What a `ginka://` link asks for, fitted to what this machine has.

use ginka_protocol::model::{AgentStatus, LinkTarget};

/// The agent and the model a new conversation from a link starts with, and
/// what the link asks for that is not here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Start {
    /// The agent, when the link names one that can be used.
    pub agent: Option<String>,
    /// One of its models.
    pub model: Option<String>,
    /// What was asked for and is not here, as the link wrote it.
    pub missing: Vec<String>,
}

/// Find what `target` asks for among `agents`. A model alone finds its agent.
pub fn start(target: &LinkTarget, agents: &[AgentStatus]) -> Start {
    let mut start = Start {
        missing: target.missing_repository.iter().cloned().collect(),
        ..Start::default()
    };
    let ready = || agents.iter().filter(|agent| agent.is_ready());
    let called =
        |wanted: &str, names: [&str; 2]| names.iter().any(|name| name.eq_ignore_ascii_case(wanted));
    let agent = target.agent.as_ref().and_then(|wanted| {
        let found = ready().find(|agent| called(wanted, [&agent.id, &agent.display_name]));
        if found.is_none() {
            start.missing.push(wanted.clone());
        }
        found
    });
    let model_of = |agent: &AgentStatus, wanted: &str| {
        let model = agent
            .models
            .iter()
            .find(|model| called(wanted, [&model.id, &model.label]))?;
        Some((agent.id.clone(), model.id.clone()))
    };
    start.agent = agent.map(|agent| agent.id.clone());
    if let Some(wanted) = &target.model {
        let found = match (agent, &target.agent) {
            (Some(agent), _) => model_of(agent, wanted),
            (None, None) => ready().find_map(|agent| model_of(agent, wanted)),
            // Another agent's model would not be what was asked for.
            (None, Some(_)) => None,
        };
        match found {
            Some((agent, model)) => {
                start.agent = Some(agent);
                start.model = Some(model);
            }
            None => start.missing.push(wanted.clone()),
        }
    }
    start
}

/// What to tell the reader about a link that did not open as it was written.
pub fn notice(missing: &[String], cleaned: bool, draft_kept: bool) -> Option<String> {
    let mut said = Vec::new();
    if draft_kept {
        said.push(rust_i18n::t!("link.draft_kept").to_string());
    }
    if cleaned {
        said.push(rust_i18n::t!("link.cleaned").to_string());
    }
    if !missing.is_empty() {
        said.push(rust_i18n::t!("link.missing", what = missing.join(", ")).to_string());
    }
    (!said.is_empty()).then(|| said.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::provider::ProviderModel;

    fn agent(id: &str, name: &str, installed: bool, models: &[&str]) -> AgentStatus {
        AgentStatus {
            id: id.into(),
            display_name: name.into(),
            program: id.into(),
            installed,
            version: None,
            authenticated: None,
            detail: None,
            models: models
                .iter()
                .map(|id| ProviderModel {
                    id: id.to_string(),
                    label: id.to_uppercase(),
                    is_default: false,
                    reasoning_efforts: Vec::new(),
                    service_tiers: Vec::new(),
                    added: false,
                    favorite: false,
                })
                .collect(),
            takes_unlisted_models: false,
            install: None,
        }
    }

    #[test]
    fn what_is_not_here_is_named_and_the_rest_still_applies() {
        let agents = [
            agent("claude", "Claude Code", true, &["opus"]),
            agent("codex", "Codex", true, &["gpt-5.5"]),
            agent("gemini", "Gemini CLI", false, &["flash"]),
        ];
        let asked = |agent: Option<&str>, model: Option<&str>| {
            let target = LinkTarget {
                agent: agent.map(String::from),
                model: model.map(String::from),
                ..LinkTarget::default()
            };
            let start = start(&target, &agents);
            (start.agent, start.model, start.missing)
        };
        let some = |text: &str| Some(text.to_string());
        assert_eq!(asked(None, None), (None, None, vec![]));
        assert_eq!(
            asked(Some("Codex"), Some("GPT-5.5")),
            (some("codex"), some("gpt-5.5"), vec![])
        );
        assert_eq!(
            asked(None, Some("opus")),
            (some("claude"), some("opus"), vec![])
        );
        assert_eq!(
            asked(Some("codex"), Some("opus")),
            (some("codex"), None, vec!["opus".into()])
        );
        assert_eq!(
            asked(Some("gemini"), Some("opus")),
            (None, None, vec!["gemini".into(), "opus".into()])
        );
        assert_eq!(notice(&[], false, false), None);
        assert!(notice(&["o/r".into()], true, true).unwrap().contains("o/r"));
    }
}
