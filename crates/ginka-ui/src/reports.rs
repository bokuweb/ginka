//! The Reports surface's view model: what the work cost, by day, by agent
//! and by login, and each login's rate-limit windows with the reading's age
//! (`docs/accounts.md` §11).
//!
//! Numbers are formatted here rather than in the view so the formatting has
//! tests: a cost of `None` prints as nothing, never as `$0.00`, because zero
//! would be a claim that the work was free.

use ginka_protocol::model::{PlanSnapshot, UsageRow, UsageTotals};
use ginka_protocol::{ContextUsage, Usage};

/// The usage report as the daemon answers it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageReport {
    /// Totals per calendar day.
    pub by_day: Vec<UsageRow>,
    /// Totals per agent (provider).
    pub by_agent: Vec<UsageRow>,
    /// Totals per login.
    pub by_account: Vec<UsageRow>,
    /// The latest reading per login, for those that have one.
    pub plans: Vec<PlanSnapshot>,
    /// When the rate table behind any estimate was fetched.
    pub rates_fetched_at: Option<i64>,
    /// By model and by project, including agents run outside Ginka.
    pub by_model: Vec<UsageRow>,
    /// By project, including agents run outside Ginka.
    pub by_project: Vec<UsageRow>,
    /// The models that were asked for; everything when empty.
    pub asked: Vec<String>,
}

/// Choose `model` for the report, or leave it out again.
pub fn toggle_model(chosen: &mut Vec<String>, model: &str) {
    let before = chosen.len();
    chosen.retain(|name| name != model);
    if chosen.len() == before {
        chosen.push(model.to_string());
    }
}

impl UsageReport {
    /// Whether there is anything to draw at all.
    pub fn is_empty(&self) -> bool {
        // A choice of models can leave the days empty, and has to stay
        // visible to be undone.
        self.by_day.is_empty() && self.plans.is_empty() && self.asked.is_empty()
    }

    /// Replace one login's reading, or add it: what a push carries.
    pub fn set_plan(&mut self, snapshot: PlanSnapshot) {
        self.plans.retain(|known| known.account != snapshot.account);
        self.plans.push(snapshot);
    }
}

/// `12.3k in · 1.2k out · 4 turns · $0.42` — the totals of one row.
pub fn totals_line(totals: &UsageTotals) -> String {
    let mut parts = vec![
        format!("{} in", compact(totals.input_tokens)),
        format!("{} out", compact(totals.output_tokens)),
    ];
    if totals.cache_read_tokens > 0 {
        parts.push(format!("{} cached", compact(totals.cache_read_tokens)));
    }
    parts.push(format!("{} turns", totals.turns));
    if let Some(cost) = totals.cost_usd {
        // Priced from the public table rather than by the vendor: an
        // estimate, and marked as one (§3.3 N13).
        let about = if totals.estimated { "≈" } else { "" };
        parts.push(format!("{about}${cost:.2}"));
    }
    if totals.unpriced > 0 {
        parts.push(format!("{} unpriced", totals.unpriced));
    }
    parts.join(" · ")
}

/// One line per window of a reading: `5h · 92% · resets in 40m`, with *at
/// the wall* passed in by the caller, who owns the words.
pub fn window_lines(snapshot: &PlanSnapshot, now: i64, at_the_wall: &str) -> Vec<String> {
    snapshot
        .usage
        .windows
        .iter()
        .map(|window| {
            let mut parts = vec![window.label.clone(), format!("{:.0}%", window.used_percent)];
            if window.is_exhausted() {
                parts.push(at_the_wall.to_string());
            }
            let reset = window.reset_label(now);
            if !reset.is_empty() {
                parts.push(reset);
            }
            parts.join(" · ")
        })
        .collect()
}

/// A token count short enough for a row: `950`, `12.3k`, `4.0M`.
pub fn compact(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

/// The current session's billed-token count in one chip-sized number.
///
/// Provider usage treats cache reads and reasoning as breakdowns of input and
/// output respectively, so adding those fields again would visibly overstate
/// consumption. `None` distinguishes no reading yet from a real zero.
pub fn session_token_count(usage: &Usage) -> Option<String> {
    let total = usage.input_tokens.saturating_add(usage.output_tokens);
    (total > 0).then(|| compact(total))
}

/// A compact current-context reading kept visually distinct from cumulative
/// session tokens.
pub fn context_window_summary(usage: &ContextUsage) -> String {
    format!(
        "{:.0}% · {} / {}",
        usage.used_percent(),
        compact(usage.used_tokens),
        compact(usage.window_tokens)
    )
}

/// Whether the current context can be compacted without interrupting a turn.
pub fn can_compact_context(usage: Option<&ContextUsage>, session_busy: bool) -> bool {
    !session_busy && usage.is_some_and(|usage| usage.can_compact)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_chosen_and_left_out_again() {
        let mut chosen = Vec::new();
        toggle_model(&mut chosen, "opus");
        toggle_model(&mut chosen, "sol");
        assert_eq!(chosen, ["opus", "sol"]);
        toggle_model(&mut chosen, "opus");
        assert_eq!(chosen, ["sol"]);
    }
    use ginka_protocol::AccountId;
    use ginka_protocol::model::{PlanSource, PlanUsage, PlanWindow};

    #[test]
    fn a_row_says_what_was_spent_and_prices_it_only_when_priced() {
        let priced = UsageTotals {
            input_tokens: 12_345,
            output_tokens: 1_200,
            cache_read_tokens: 0,
            reasoning_tokens: 0,
            cost_usd: Some(0.42),
            turns: 4,
            ..UsageTotals::default()
        };
        assert_eq!(
            totals_line(&priced),
            "12.3k in · 1.2k out · 4 turns · $0.42"
        );
        let unpriced = UsageTotals {
            cost_usd: None,
            cache_read_tokens: 900,
            ..priced
        };
        // No `$0.00`: zero would be a claim that the work was free.
        assert_eq!(
            totals_line(&unpriced),
            "12.3k in · 1.2k out · 900 cached · 4 turns"
        );
    }

    #[test]
    fn an_estimated_cost_and_what_could_not_be_priced_are_both_said() {
        let totals = UsageTotals {
            input_tokens: 1_000_000,
            output_tokens: 0,
            cost_usd: Some(1.25),
            turns: 3,
            estimated: true,
            unpriced: 2,
            ..UsageTotals::default()
        };
        assert_eq!(
            totals_line(&totals),
            "1.0M in · 0 out · 3 turns · ≈$1.25 · 2 unpriced"
        );
        let nothing_known = UsageTotals {
            cost_usd: None,
            estimated: false,
            unpriced: 1,
            ..totals
        };
        assert_eq!(
            totals_line(&nothing_known),
            "1.0M in · 0 out · 3 turns · 1 unpriced"
        );
    }

    #[test]
    fn counts_are_shortened_the_way_a_reader_rounds_them() {
        assert_eq!(compact(950), "950");
        assert_eq!(compact(12_345), "12.3k");
        assert_eq!(compact(4_000_000), "4.0M");
    }

    #[test]
    fn session_token_count_is_visible_without_double_counting_cache() {
        let usage = Usage {
            input_tokens: 12_345,
            output_tokens: 1_200,
            cache_read_tokens: 9_000,
            reasoning_tokens: 600,
            cost_usd: Some(0.42),
        };

        assert_eq!(session_token_count(&usage).as_deref(), Some("13.5k"));
        assert_eq!(session_token_count(&Usage::default()), None);
    }

    #[test]
    fn context_summary_distinguishes_the_current_window_from_session_tokens() {
        let usage = ContextUsage {
            used_tokens: 32_000,
            window_tokens: 128_000,
            can_compact: false,
        };

        assert_eq!(context_window_summary(&usage), "25% · 32.0k / 128.0k");
    }

    #[test]
    fn compact_is_offered_only_for_an_idle_supported_context() {
        let supported = ContextUsage {
            used_tokens: 32_000,
            window_tokens: 128_000,
            can_compact: true,
        };
        let unsupported = ContextUsage {
            can_compact: false,
            ..supported
        };

        assert!(can_compact_context(Some(&supported), false));
        assert!(!can_compact_context(Some(&supported), true));
        assert!(!can_compact_context(Some(&unsupported), false));
        assert!(!can_compact_context(None, false));
    }

    #[test]
    fn every_window_of_a_reading_gets_a_line() {
        let snapshot = PlanSnapshot {
            account: AccountId("codex".into()),
            usage: PlanUsage {
                reset_credits: None,
                plan: Some("pro".into()),
                windows: vec![
                    PlanWindow {
                        label: "5h".into(),
                        used_percent: 100.0,
                        resets_at: Some(1_000 + 2_400),
                    },
                    PlanWindow {
                        label: "week".into(),
                        used_percent: 40.0,
                        resets_at: None,
                    },
                ],
            },
            observed_at: 1_000,
            source: PlanSource::Fetched,
        };
        assert_eq!(
            window_lines(&snapshot, 1_000, "at the wall"),
            vec!["5h · 100% · at the wall · resets in 40m", "week · 40%"]
        );
    }

    #[test]
    fn a_pushed_reading_replaces_the_last_one_for_its_login() {
        let reading = |used: f64| PlanSnapshot {
            account: AccountId("codex".into()),
            usage: PlanUsage {
                reset_credits: None,
                plan: None,
                windows: vec![PlanWindow {
                    label: "week".into(),
                    used_percent: used,
                    resets_at: None,
                }],
            },
            observed_at: 0,
            source: PlanSource::Reported,
        };
        let narrowed = UsageReport {
            asked: vec!["opus".into()],
            ..UsageReport::default()
        };
        assert!(!narrowed.is_empty(), "the choice can be undone");
        let mut report = UsageReport::default();
        assert!(report.is_empty());
        report.set_plan(reading(40.0));
        report.set_plan(reading(41.0));
        assert_eq!(report.plans.len(), 1);
        assert_eq!(report.plans[0].usage.windows[0].used_percent, 41.0);
        assert!(!report.is_empty());
    }
}
