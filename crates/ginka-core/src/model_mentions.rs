//! Naming a model in a prompt, by `@"model:agent/model"`.
//!
//! "Have that one review it" needs the agent asked to know which one is meant
//! and how to reach it. A prompt names a model as the composer writes it, and
//! the agent is told after the prompt what `ginka_session_start` takes for it.
//! Nothing else follows from a name: the conversation stays on its own model.
//! Only the agent sees the addition; the transcript keeps what was typed.

use ginka_protocol::provider::is_model_id;

/// The most models one prompt explains.
const MOST: usize = 8;
/// The longest name taken for a model's.
const LONGEST: usize = 200;

/// What goes after `prompt` for the models it names; empty when it names none.
pub fn explained(prompt: &str) -> String {
    let named = named(prompt);
    if named.is_empty() {
        return String::new();
    }
    let mut told = String::from(
        "\n\n---\n\nThe models named above with `@\"model:…\"` are ones Ginka can start a \
         conversation with. Naming one does not change who is asked: that is still you. Where \
         the prompt wants something done by one of them and you have the `ginka_session_start` \
         tool, start it there with:\n",
    );
    for (agent, model) in named.iter().take(MOST) {
        told.push_str(&format!("\n- agent `{agent}`, model `{model}`"));
    }
    told.push('\n');
    told
}

/// The agents and models `prompt` names, each once.
fn named(prompt: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    for (at, mark) in prompt.match_indices("@\"model:") {
        let Some((inside, _)) = prompt[at + mark.len()..].split_once('"') else {
            continue;
        };
        // The model may have slashes of its own: `opencode/openai/gpt-5`.
        let Some((agent, model)) = inside.split_once('/') else {
            continue;
        };
        let is_agent = !agent.is_empty()
            && agent
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        let is_model = is_model_id(model) && !model.contains(|c: char| c == '`' || c.is_control());
        if is_agent && is_model && inside.len() <= LONGEST && !found.contains(&(agent, model)) {
            found.push((agent, model));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_names_models_by_agent_and_id() {
        assert_eq!(
            named(
                "Ask @\"model:codex/gpt-5.5\"に, then @\"model:opencode/openai/gpt-5\", \
                 then @\"model:codex/gpt-5.5\"."
            ),
            [("codex", "gpt-5.5"), ("opencode", "openai/gpt-5")]
        );
        for other in [
            "@model:codex/gpt",
            "@\"model:codex\"",
            "@\"model:/gpt\"",
            "@\"model:codex/\"",
            "@\"model:codex/a b\"",
            "@\"model:codex/a`b\"",
            "@\"model:codex/gpt",
            "@\"chat:model #3f2a1b9c\"",
        ] {
            assert!(named(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn the_agent_is_told_how_to_reach_them_and_nothing_when_there_are_none() {
        assert_eq!(explained("Fix the model"), "");
        let told = explained("Have @\"model:codex/gpt-5.5\" review this");
        assert!(told.contains("agent `codex`, model `gpt-5.5`"), "{told}");
        assert!(told.contains("ginka_session_start"), "{told}");
    }
}
