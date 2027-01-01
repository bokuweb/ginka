//! Claude Code's rate-limit windows, as the CLI itself reports them.
//!
//! Two places say a percentage. Asked with the `get_usage` control request,
//! the CLI answers for the whole account without running a turn; during a
//! turn it prints a `rate_limit_event` whenever the service tells it where
//! one window stands. Neither needs the login's credential, which stays with
//! the CLI that owns it (`docs/accounts.md` §6).
//!
//! The shapes are Claude Code 2.1's. A CLI too old to know the request says
//! so, or says nothing, and the gauge falls back to what a refused turn says.

use chrono::DateTime;
use ginka_protocol::model::{PlanUsage, PlanWindow};
use serde_json::{Value, json};

/// What is written to the CLI to have it report its windows.
pub fn request() -> Vec<String> {
    let ask = |id: &str, subtype: &str| {
        json!({"type": "control_request", "request_id": id, "request": {"subtype": subtype}})
            .to_string()
    };
    vec![ask("init", "initialize"), ask(USAGE, "get_usage")]
}

/// The id the answer to the usage request carries.
const USAGE: &str = "usage";

/// The windows in the answer to [`request`], if `line` is that answer.
///
/// A login with no subscription behind it — an API key — has no windows, and
/// says so: that is `None`, not an empty gauge.
pub fn answer(line: &str) -> Option<PlanUsage> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    let response = value.get("response")?;
    if value["type"] != "control_response" || response["request_id"] != USAGE {
        return None;
    }
    let usage = response.get("response")?;
    let limits = usage.get("rate_limits")?;
    let mut windows: Vec<PlanWindow> = [("five_hour", "5h"), ("seven_day", "week")]
        .into_iter()
        .filter_map(|(key, label)| window(label.to_string(), limits.get(key)?))
        .collect();
    // One model's own week, on the plans that have one.
    for scoped in limits["model_scoped"].as_array().into_iter().flatten() {
        if let Some(name) = scoped["display_name"].as_str() {
            windows.extend(window(format!("{} week", name.to_lowercase()), scoped));
        }
    }
    (!windows.is_empty()).then(|| PlanUsage {
        reset_credits: None,
        plan: usage["subscription_type"].as_str().map(str::to_string),
        windows,
    })
}

fn window(label: String, value: &Value) -> Option<PlanWindow> {
    Some(PlanWindow {
        label,
        used_percent: value["utilization"].as_f64()?,
        resets_at: value["resets_at"]
            .as_str()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|time| time.timestamp()),
    })
}

/// The one window a `rate_limit_event` is about.
///
/// The service sends the share only once it is worth warning about, so an
/// event without one says nothing the gauge can show. A refused window is at
/// the wall, unless the account is paying its way past it.
pub fn event(message: &Value) -> Option<PlanUsage> {
    let info = message.get("rate_limit_info")?;
    let label = match info["rateLimitType"].as_str()? {
        "five_hour" => "5h".to_string(),
        "seven_day" => "week".to_string(),
        scoped => format!("{} week", scoped.strip_prefix("seven_day_")?),
    };
    let refused = info["status"] == "rejected" && info["isUsingOverage"] != true;
    let used_percent = if refused {
        100.0
    } else {
        info["utilization"].as_f64()? * 100.0
    };
    Some(PlanUsage {
        reset_credits: None,
        plan: None,
        windows: vec![PlanWindow {
            label,
            used_percent,
            resets_at: info["resetsAt"].as_i64(),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_says_where_every_window_stands() {
        let usage = answer(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"usage","response":{
                "subscription_type":"max","rate_limits_available":true,"rate_limits":{
                "five_hour":{"utilization":12,"resets_at":"2026-07-18T14:39:00Z"},
                "seven_day":{"utilization":40.5,"resets_at":null},
                "model_scoped":[{"display_name":"Opus","utilization":70,"resets_at":"2026-07-20T00:00:00Z"}]}}}}"#,
        )
        .unwrap();
        assert_eq!(usage.plan.as_deref(), Some("max"));
        let shown: Vec<(&str, f64, Option<i64>)> = usage
            .windows
            .iter()
            .map(|window| (window.label.as_str(), window.used_percent, window.resets_at))
            .collect();
        assert_eq!(
            shown,
            vec![
                ("5h", 12.0, Some(1_784_385_540)),
                ("week", 40.5, None),
                ("opus week", 70.0, Some(1_784_505_600)),
            ]
        );
    }

    #[test]
    fn a_login_with_no_subscription_has_no_windows() {
        // Recorded from Claude Code 2.1.358, signed in to nothing.
        let none = r#"{"type":"control_response","response":{"subtype":"success","request_id":"usage","response":{"subscription_type":null,"rate_limits_available":false,"rate_limits":null}}}"#;
        assert_eq!(answer(none), None);
        assert_eq!(
            answer(
                r#"{"type":"control_response","response":{"subtype":"success","request_id":"init","response":{}}}"#
            ),
            None
        );
        assert_eq!(answer("not json"), None);
    }

    #[test]
    fn a_turn_says_where_one_window_stands() {
        let read = |info: Value| event(&json!({"rate_limit_info": info}));
        let near = read(
            json!({"status": "allowed_warning", "rateLimitType": "seven_day",
            "utilization": 0.91, "resetsAt": 1_784_505_600}),
        )
        .unwrap();
        assert_eq!(near.windows[0].label, "week");
        assert_eq!(near.windows[0].used_percent.round(), 91.0);
        let refused = read(json!({"status": "rejected", "rateLimitType": "five_hour",
            "resetsAt": 1_784_505_600}))
        .unwrap();
        assert!(refused.windows[0].is_exhausted());
        assert_eq!(
            read(json!({"status": "allowed", "rateLimitType": "five_hour"})),
            None
        );
        assert_eq!(
            read(json!({"status": "allowed", "rateLimitType": "overage", "utilization": 0.1})),
            None
        );
    }
}
