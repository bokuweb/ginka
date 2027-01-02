//! The daemon's on/off settings as the settings page offers them.
//!
//! The daemon answers its settings as one JSON document (`DaemonSettings`)
//! and takes changes one key at a time (`UpdateDaemonSettings`), the same
//! surface `ginka settings` uses. The page shows only the switches a reader
//! is expected to flip; the rest stay a CLI concern.

/// The switches the settings page offers, in the order it lists them.
pub const TOGGLES: [&str; 7] = [
    "archive_closed_pull_requests",
    "keep_awake",
    "resume_after_limit",
    "suggest_prompts",
    "similar_search",
    "fetch_rates",
    "scan_vendor_logs",
];

/// Each offered switch the daemon's settings document has, with its value.
/// A key missing or not a boolean — an older or newer daemon — is left out
/// rather than shown wrong; a document that does not parse offers nothing.
pub fn toggles(json: &str) -> Vec<(&'static str, bool)> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    TOGGLES
        .into_iter()
        .filter_map(|key| fields.get(key)?.as_bool().map(|on| (key, on)))
        .collect()
}

/// A rule that counts in days, as the settings page offers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaysRule {
    /// The daemon's name for the setting.
    pub key: &'static str,
    /// What is in force; 0 is never.
    pub now: u32,
    /// What can be chosen. One set from the CLI is offered too, so the page
    /// shows what is in force.
    pub choices: Vec<u32>,
}

/// The rules for archiving idle workspaces and for removing the folders of
/// archived ones. One the daemon does not have is left out.
pub fn days_rules(json: &str) -> Vec<DaysRule> {
    let Ok(settings) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    ["archive_idle_days", "cleanup_archived_days"]
        .into_iter()
        .filter_map(|key| {
            let now = u32::try_from(settings.get(key)?.as_u64()?).ok()?;
            let mut choices = vec![0, 7, 14, 30];
            if !choices.contains(&now) {
                choices.push(now);
                choices.sort_unstable();
            }
            Some(DaysRule { key, now, choices })
        })
        .collect()
}

/// What the user said models cost, as `(model, what was said)` in model
/// order: `$3 in · $15 out`, or the model one is counted as.
pub fn model_prices(json: &str) -> Vec<(String, String)> {
    let Ok(settings) = serde_json::from_str::<Prices>(json) else {
        return Vec::new();
    };
    let prices = settings.model_prices.into_iter().map(|(model, price)| {
        let mut said = format!("${} in · ${} out", price.input, price.output);
        for (cost, what) in [
            (price.cache_read, "cached"),
            (price.cache_write, "cache write"),
        ] {
            if let Some(cost) = cost {
                said.push_str(&format!(" · ${cost} {what}"));
            }
        }
        (model, said)
    });
    let aliases = settings
        .model_aliases
        .into_iter()
        .map(|(model, other)| (model, format!("= {other}")));
    let mut said: Vec<_> = prices.chain(aliases).collect();
    said.sort();
    said
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Prices {
    model_prices: std::collections::BTreeMap<String, ginka_protocol::model::ModelPrice>,
    model_aliases: std::collections::BTreeMap<String, String>,
}

/// A price as it was typed: dollars per million tokens, with or without the
/// dollar sign.
pub fn price(text: &str) -> Option<f64> {
    text.trim()
        .trim_start_matches('$')
        .parse()
        .ok()
        .filter(|cost: &f64| cost.is_finite() && *cost >= 0.0)
}

/// The `UpdateDaemonSettings` value that sets a switch.
pub fn value(on: bool) -> String {
    on.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_days_in_force_are_always_a_choice() {
        let rule = |key, now, choices: &[u32]| DaysRule {
            key,
            now,
            choices: choices.to_vec(),
        };
        assert_eq!(
            days_rules(r#"{"cleanup_archived_days": 10, "archive_idle_days": 7}"#),
            [
                rule("archive_idle_days", 7, &[0, 7, 14, 30]),
                rule("cleanup_archived_days", 10, &[0, 7, 10, 14, 30]),
            ]
        );
        assert!(days_rules("{}").is_empty(), "a daemon without them");
    }

    #[test]
    fn prices_read_back_as_they_were_set() {
        let json = r#"{"port": 0,
            "model_prices": {"orbit-2": {"input": 3.0, "output": 15.0, "cache_read": 0.3}},
            "model_aliases": {"orbit-1": "gpt-5"}}"#;
        assert_eq!(
            model_prices(json),
            [
                ("orbit-1".to_string(), "= gpt-5".to_string()),
                (
                    "orbit-2".to_string(),
                    "$3 in · $15 out · $0.3 cached".to_string()
                ),
            ]
        );
        assert_eq!(price(" $2.5"), Some(2.5));
        assert_eq!(price("-1"), None);
        assert_eq!(price("free"), None);
    }

    #[test]
    fn the_offered_switches_are_read_in_order() {
        let json = r#"{
            "port": 0,
            "scan_vendor_logs": false,
            "keep_awake": true,
            "fetch_rates": true,
            "resume_after_limit": false
        }"#;
        assert_eq!(
            toggles(json),
            [
                ("keep_awake", true),
                ("resume_after_limit", false),
                ("fetch_rates", true),
                ("scan_vendor_logs", false),
            ]
        );
    }

    #[test]
    fn a_missing_or_mistyped_switch_is_left_out() {
        let json = r#"{"keep_awake": "yes", "fetch_rates": true}"#;
        assert_eq!(toggles(json), [("fetch_rates", true)]);
        assert!(toggles("not json").is_empty());
        assert!(toggles("[]").is_empty());
    }

    #[test]
    fn every_offered_switch_is_one_the_daemon_has() {
        // Pinned against the daemon's own type, so renaming a setting there
        // cannot quietly drop its switch from the page.
        let json = serde_json::to_string(&ginka_core::settings::DaemonSettings::default()).unwrap();
        assert_eq!(toggles(&json).len(), TOGGLES.len());
    }

    #[test]
    fn a_switch_is_written_as_json() {
        assert_eq!(value(true), "true");
        assert_eq!(value(false), "false");
    }
}
