//! The models Claude Code offers, as the CLI itself lists them.
//!
//! The answer to the `initialize` control request carries what its own
//! `/model` menu shows, without running a turn. What an alias stands for
//! depends on the version installed, so only the CLI can say it.
//!
//! The shapes are Claude Code 2.1's. An answer without a list leaves the
//! driver's static aliases in place.

use ginka_protocol::provider::{ProviderModel, ProviderOption};
use serde_json::{Value, json};

/// The id the answer to the request carries.
const MODELS: &str = "models";

/// Keep an explicit version available even on CLIs with an older Opus alias.
///
/// Where the CLI's own alias already stands for that version the two rows
/// would read the same, so the explicit one says what sets it apart: it stays
/// on this version when the alias moves on.
pub(super) fn with_opus_56(mut rows: Vec<ProviderModel>) -> Vec<ProviderModel> {
    const ID: &str = "claude-opus-5-6";
    if let Some(model) = rows.iter_mut().find(|row| row.id == ID) {
        // Some CLIs give even a pinned version a family-only display name.
        if !model.label.contains("5.6") {
            model.label = "Opus 5.6".into();
        }
    } else {
        let efforts = ["low", "medium", "high", "xhigh", "max"];
        let label = if rows.iter().any(|row| row.label == "Opus 5.6") {
            "Opus 5.6 (pinned)"
        } else {
            "Opus 5.6"
        };
        rows.insert(
            0,
            ProviderModel::new(ID, label)
                .with_reasoning_efforts(efforts.map(|level| ProviderOption::new(level, level))),
        );
    }
    rows
}

/// What is written to the CLI to have it list its models.
pub fn request() -> Vec<String> {
    vec![
        json!({"type": "control_request", "request_id": MODELS, "request": {"subtype": "initialize"}})
            .to_string(),
    ]
}

/// The models in the answer to [`request`], if `line` is that answer.
///
/// The CLI's own `default` entry is left out: every picker already has a row
/// for the provider's default, which is asked for by naming no model.
pub fn answer(line: &str) -> Option<Vec<ProviderModel>> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let response = value.get("response")?;
    if value["type"] != "control_response" || response["request_id"] != MODELS {
        return None;
    }
    let rows = response.get("response")?.get("models")?.as_array()?;
    Some(
        rows.iter()
            .filter_map(|row| {
                let id = row["value"].as_str().filter(|id| *id != "default")?;
                let efforts = row["supportedEffortLevels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|level| ProviderOption::new(level, level));
                Some(
                    ProviderModel::new(id, label(row).unwrap_or(id))
                        .with_reasoning_efforts(efforts),
                )
            })
            .collect(),
    )
}

/// What to call a model: with its version when the CLI says it.
///
/// `displayName` is the family alone (`Opus`); the version leads the
/// description (`Opus 4.8 with 1M context · Best for …`).
fn label(row: &Value) -> Option<&str> {
    let name = row["displayName"].as_str().filter(|name| !name.is_empty());
    let versioned = row["description"]
        .as_str()
        .and_then(|text| text.split_once(" · "))
        .map(|(lead, _)| lead.trim())
        .filter(|lead| name.is_some_and(|name| lead.starts_with(name)));
    versioned.or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(line: &str) -> Option<Vec<(String, String)>> {
        Some(
            answer(line)?
                .into_iter()
                .map(|model| (model.id, model.label))
                .collect(),
        )
    }

    #[test]
    fn opus_56_is_selectable_even_when_opus_points_elsewhere() {
        use crate::driver::AgentDriver;
        let old = r#"{"type":"control_response","response":{"request_id":"models","response":{"models":[{"value":"opus","displayName":"Opus 4.8"}]}}}"#;
        let current = r#"{"type":"control_response","response":{"request_id":"models","response":{"models":[{"value":"claude-opus-5-6","displayName":"Opus","supportedEffortLevels":["high"]}]}}}"#;
        let driver = super::super::ClaudeDriver::default();
        for rows in [
            driver.models(),
            driver.parse_model_catalogue(old).unwrap(),
            driver.parse_model_catalogue(current).unwrap(),
        ] {
            let mut matches = rows.iter().filter(|row| row.id == "claude-opus-5-6");
            assert_eq!(matches.next().unwrap().label, "Opus 5.6");
            assert!(matches.next().is_none());
        }
        let listed = driver.parse_model_catalogue(current).unwrap();
        assert_eq!(listed[0].reasoning_efforts.len(), 1);
        assert!(listed[0].supports_reasoning_effort("high"));
    }

    #[test]
    fn a_pinned_version_does_not_read_like_the_alias_beside_it() {
        let rows = with_opus_56(vec![
            ProviderModel::new("opus", "Opus 5.6"),
            ProviderModel::new("haiku", "Haiku 4.5"),
        ]);
        let labels: Vec<_> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["Opus 5.6 (pinned)", "Opus 5.6", "Haiku 4.5"]);
    }

    #[test]
    fn the_cli_says_which_version_an_alias_is() {
        // Claude Code 2.1.197, cut down to the fields read here.
        let line = r#"{"type":"control_response","response":{"subtype":"success","request_id":"models","response":{"commands":[],"models":[
            {"value":"default","displayName":"Default (recommended)","description":"Opus 4.8 with 1M context · Best for everyday, complex tasks"},
            {"value":"opus[1m]","displayName":"Opus","description":"Opus 4.8 with 1M context · Best for everyday, complex tasks"},
            {"value":"haiku","displayName":"Haiku","description":"Haiku 4.5 · Fastest for quick answers"}]}}}"#;
        assert_eq!(
            listed(line).unwrap(),
            [
                ("opus[1m]".into(), "Opus 4.8 with 1M context".into()),
                ("haiku".into(), "Haiku 4.5".into()),
            ]
        );
    }

    #[test]
    fn a_model_offers_only_the_reasoning_levels_the_cli_lists_for_it() {
        let line = r#"{"type":"control_response","response":{"request_id":"models","response":{"models":[
            {"value":"opus","displayName":"Opus","supportedEffortLevels":["low","max"]},
            {"value":"haiku","displayName":"Haiku"}]}}}"#;
        let models = answer(line).unwrap();
        assert!(models[0].supports_reasoning_effort("max"));
        assert!(!models[0].supports_reasoning_effort("high"));
        assert!(models[1].reasoning_efforts.is_empty());
    }

    #[test]
    fn a_description_that_does_not_name_the_model_is_not_its_label() {
        let line = r#"{"type":"control_response","response":{"request_id":"models","response":{"models":[
            {"value":"custom","displayName":"Custom","description":"From settings · yours"},
            {"value":"bare"}]}}}"#;
        assert_eq!(
            listed(line).unwrap(),
            [
                ("custom".into(), "Custom".into()),
                ("bare".into(), "bare".into())
            ]
        );
    }

    #[test]
    fn anything_else_is_not_a_catalogue() {
        for line in [
            "not json",
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"control_response","response":{"request_id":"usage","response":{"models":[]}}}"#,
            r#"{"type":"control_response","response":{"request_id":"models","subtype":"error"}}"#,
        ] {
            assert_eq!(answer(line), None, "{line}");
        }
    }
}
