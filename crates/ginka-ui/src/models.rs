//! Model-picker decisions shared by the composer view.

use ginka_protocol::model::AgentStatus;
use ginka_protocol::provider::ProviderModel;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher};

/// The providers installed here.
///
/// One whose models are not known yet is there for its default: most ACP
/// agents say what they have only once a conversation with them is open.
///
/// A signed-out CLI stays in the list: hiding it made the picker look as if
/// the provider did not exist, when the fix is one `login` away — and the
/// user may be signing in in another window. The panel says so instead
/// (see [`signed_out`]).
pub fn available_providers(agents: &[AgentStatus]) -> Vec<&AgentStatus> {
    agents.iter().filter(|agent| agent.installed).collect()
}

/// Whether the CLI said it is not signed in. Unknown is not signed out.
pub fn signed_out(agent: &AgentStatus) -> bool {
    agent.authenticated == Some(false)
}

/// Which list the picker shows while nothing is searched for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tab {
    /// The marked models of every agent.
    Favorites,
    /// Everything one agent offers, by driver id.
    Agent(String),
}

/// One row of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The agent it belongs to, by driver id.
    pub agent: String,
    /// What choosing it does.
    pub pick: Pick,
}

/// What a row stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    /// Whatever the agent runs by itself.
    Default,
    /// One of its models.
    Model(ProviderModel),
    /// A model it does not list, by the id typed.
    Add(String),
}

/// The rows to offer, in order.
///
/// A search goes over every provider at hand, best match first, and a model
/// of the agent on screen before an equal one elsewhere; signed-out agents
/// come last. Otherwise it is the tab's list, favorites on top.
pub fn choices(providers: &[AgentStatus], tab: &Tab, query: &str) -> Vec<Choice> {
    let row = |agent: &AgentStatus, pick| Choice {
        agent: agent.id.clone(),
        pick,
    };
    let on_screen = match tab {
        Tab::Agent(id) => providers.iter().find(|agent| agent.id == *id),
        Tab::Favorites => None,
    };
    if !query.trim().is_empty() {
        let mut found: Vec<_> = providers
            .iter()
            .flat_map(|agent| agent.models.iter().map(move |model| (agent, model)))
            .filter_map(|(agent, model)| Some((score(model, query)?, agent, model)))
            .collect();
        found.sort_by_key(|(score, agent, model)| {
            (
                signed_out(agent),
                std::cmp::Reverse(*score),
                on_screen.is_some_and(|on_screen| on_screen.id != agent.id),
                !model.favorite,
            )
        });
        let mut rows: Vec<Choice> = found
            .into_iter()
            .map(|(_, agent, model)| row(agent, Pick::Model(model.clone())))
            .collect();
        rows.extend(on_screen.and_then(|agent| {
            new_model_candidate(agent, query).map(|id| row(agent, Pick::Add(id)))
        }));
        return rows;
    }
    match on_screen {
        Some(agent) => {
            let mut models = agent.models.clone();
            models.sort_by_key(|model| !model.favorite);
            std::iter::once(row(agent, Pick::Default))
                .chain(
                    models
                        .into_iter()
                        .map(|model| row(agent, Pick::Model(model))),
                )
                .collect()
        }
        None => providers
            .iter()
            .flat_map(|agent| agent.models.iter().map(move |model| (agent, model)))
            .filter(|(_, model)| model.favorite)
            .map(|(agent, model)| row(agent, Pick::Model(model.clone())))
            .collect(),
    }
}

/// How well a model's id or name matches a search, if at all.
fn score(model: &ProviderModel, query: &str) -> Option<u32> {
    let pattern = Pattern::parse(query.trim(), CaseMatching::Ignore, Normalization::Smart);
    [&model.id, &model.label]
        .into_iter()
        .filter_map(|field| {
            let mut matcher = Matcher::new(Config::DEFAULT);
            let mut buffer = Vec::new();
            pattern.score(
                nucleo_matcher::Utf32Str::new(field, &mut buffer),
                &mut matcher,
            )
        })
        .max()
}

/// The id to offer adding for a search: one `agent` does not list but may
/// run.
pub fn new_model_candidate(agent: &AgentStatus, query: &str) -> Option<String> {
    let id = query.trim();
    let known = agent
        .models
        .iter()
        .any(|model| model.id == id || model.label.eq_ignore_ascii_case(id));
    (agent.takes_unlisted_models && ginka_protocol::provider::is_model_id(id) && !known)
        .then(|| id.to_string())
}

/// Every model the user added, with the agent it was added to.
pub fn added_models(agents: &[AgentStatus]) -> Vec<(&AgentStatus, &ProviderModel)> {
    agents
        .iter()
        .flat_map(|agent| agent.models.iter().map(move |model| (agent, model)))
        .filter(|(_, model)| model.added)
        .collect()
}

/// Slider stop zero leaves the choice to the provider.
pub fn effort_position(model: &ProviderModel, effort: Option<&str>) -> usize {
    model
        .reasoning_efforts
        .iter()
        .position(|item| Some(item.id.as_str()) == effort)
        .map_or(0, |i| i + 1)
}

/// Keep the provider's ordering, including levels added by future CLIs.
pub fn effort_at(model: &ProviderModel, position: usize) -> Option<&str> {
    model
        .reasoning_efforts
        .get(position.checked_sub(1)?)
        .map(|item| item.id.as_str())
}

/// Human-readable effort for the selected model, if the id is still valid.
pub fn effort_label<'a>(model: &'a ProviderModel, effort: Option<&str>) -> Option<&'a str> {
    let effort = effort?;
    model
        .reasoning_efforts
        .iter()
        .find(|option| option.id == effort)
        .map(|option| option.label.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, installed: bool, authenticated: Option<bool>) -> AgentStatus {
        AgentStatus {
            takes_unlisted_models: false,
            install: None,
            id: id.into(),
            display_name: id.into(),
            program: id.into(),
            installed,
            version: None,
            authenticated,
            detail: None,
            models: vec![
                ProviderModel::new("sonnet-4.6", "Sonnet 4.6"),
                ProviderModel::new("opus-4.1", "Opus 4.1"),
            ],
        }
    }

    #[test]
    fn installed_agents_become_provider_tabs_even_signed_out_or_without_known_models() {
        let mut no_models = agent("empty", true, Some(true));
        no_models.models.clear();
        let agents = [
            agent("claude", true, Some(true)),
            agent("signed-out", true, Some(false)),
            agent("missing", false, None),
            no_models,
        ];

        let providers = available_providers(&agents);
        assert_eq!(
            providers
                .iter()
                .map(|agent| agent.id.as_str())
                .collect::<Vec<_>>(),
            ["claude", "signed-out", "empty"]
        );
        assert!(!signed_out(providers[0]));
        assert!(signed_out(providers[1]));
    }

    #[test]
    fn a_search_for_a_model_that_is_not_listed_offers_to_add_it() {
        let mut claude = agent("claude", true, Some(true));
        assert_eq!(new_model_candidate(&claude, "opus-5"), None);
        claude.takes_unlisted_models = true;
        assert_eq!(
            new_model_candidate(&claude, " opus-5[1m] ").as_deref(),
            Some("opus-5[1m]")
        );
        for query in ["", "sonnet-4.6", "opus 4.1", "opus 5", "-p"] {
            assert_eq!(new_model_candidate(&claude, query), None, "{query:?}");
        }
        assert!(added_models(std::slice::from_ref(&claude)).is_empty());
        claude.models[1].added = true;
        let agents = [claude];
        let added = added_models(&agents);
        assert_eq!(added.len(), 1);
        assert_eq!((&*added[0].0.id, &*added[0].1.id), ("claude", "opus-4.1"));
    }

    fn names(rows: &[Choice]) -> Vec<String> {
        rows.iter()
            .map(|row| match &row.pick {
                Pick::Default => format!("{}:default", row.agent),
                Pick::Model(model) => format!("{}:{}", row.agent, model.id),
                Pick::Add(id) => format!("{}:+{id}", row.agent),
            })
            .collect()
    }

    #[test]
    fn search_matches_ids_and_labels_of_every_provider() {
        let mut signed_out = agent("away", true, Some(false));
        signed_out.models.truncate(1);
        let providers = [
            signed_out,
            agent("claude", true, Some(true)),
            agent("gateway", true, None),
        ];
        let tab = Tab::Agent("gateway".into());
        let search = |query| names(&choices(&providers, &tab, query));
        assert_eq!(
            search("SONNET"),
            ["gateway:sonnet-4.6", "claude:sonnet-4.6", "away:sonnet-4.6"]
        );
        assert_eq!(search("snt46")[0], "gateway:sonnet-4.6");
        assert!(search("unknown").is_empty());
    }

    #[test]
    fn only_the_agent_on_screen_is_offered_a_new_model() {
        let mut providers = [agent("claude", true, None), agent("codex", true, None)];
        for provider in &mut providers {
            provider.takes_unlisted_models = true;
        }
        let of = |tab| names(&choices(&providers, &tab, "fable"));
        assert_eq!(of(Tab::Agent("codex".into())), ["codex:+fable"]);
        assert!(of(Tab::Favorites).is_empty());
    }

    #[test]
    fn favorites_lead_their_own_list_and_have_one_of_their_own() {
        let mut providers = [agent("claude", true, None), agent("codex", true, None)];
        providers[0].models[1].favorite = true;
        providers[1].models[1].favorite = true;
        assert_eq!(
            names(&choices(&providers, &Tab::Agent("claude".into()), " ")),
            ["claude:default", "claude:opus-4.1", "claude:sonnet-4.6"]
        );
        assert_eq!(
            names(&choices(&providers, &Tab::Favorites, "")),
            ["claude:opus-4.1", "codex:opus-4.1"]
        );
    }

    #[test]
    fn slider_reserves_zero_for_default_and_reaches_persistent() {
        let model = ProviderModel::new("gpt", "GPT").with_reasoning_efforts(
            [
                "low",
                "medium",
                "high",
                "xhigh",
                "max",
                "ultra",
                "persistent",
            ]
            .map(|id| ginka_protocol::provider::ProviderOption::new(id, id)),
        );
        assert_eq!(effort_position(&model, None), 0);
        assert_eq!(effort_position(&model, Some("unknown")), 0);
        assert_eq!(effort_position(&model, Some("persistent")), 7);
        assert_eq!(effort_at(&model, 7), Some("persistent"));
        assert_eq!(effort_at(&model, 0), None);
    }

    #[test]
    fn the_combined_label_uses_only_an_effort_the_model_advertises() {
        let model = ProviderModel::new("gpt", "GPT").with_reasoning_efforts([
            ginka_protocol::provider::ProviderOption::new("low", "Low"),
            ginka_protocol::provider::ProviderOption::new("high", "High"),
        ]);
        assert_eq!(effort_label(&model, Some("high")), Some("High"));
        assert_eq!(effort_label(&model, Some("xhigh")), None);
        assert_eq!(effort_label(&model, None), None);
    }
}
