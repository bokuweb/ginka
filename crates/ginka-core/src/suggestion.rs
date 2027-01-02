//! What the user might say next, written by the agent's provider on its cheap
//! tier once a turn has ended.
//!
//! Asked for by whoever is about to show it, never by the daemon itself: a
//! conversation nobody is looking at costs nothing. The answer is text to put
//! in a composer, and nothing sends it but the user.

use anyhow::Result;
use ginka_protocol::model::{TranscriptEntry, TranscriptPayload};
use std::path::Path;

use crate::driver::AgentDriver;

/// How much of the conversation the model is shown, in characters.
const MAX_DIGEST: usize = 12_000;

/// How many of the last transcript entries a suggestion is made from.
pub const MAX_ENTRIES: u32 = 20_000;

/// The longest suggestion offered, in characters. A longer answer is the
/// model explaining itself rather than a prompt.
const MAX_CHARS: usize = 200;

/// What the model is asked to answer when nothing obvious follows.
const NOTHING: &str = "NONE";

/// The question, over the end of a conversation with `agent`. `None` when the
/// user has said nothing in it.
pub fn build_prompt(entries: &[TranscriptEntry], agent: &str) -> Option<String> {
    if !entries
        .iter()
        .any(|entry| matches!(entry.payload, TranscriptPayload::User { .. }))
    {
        return None;
    }
    // The summary always holds the first and the last turn, and either can be
    // a pasted log. What was said last matters most.
    let conversation = crate::handoff::trim_middle(
        &crate::handoff::summary(entries, agent, MAX_DIGEST),
        MAX_DIGEST / 3,
        MAX_DIGEST * 2 / 3,
    );
    Some(format!(
        "Below is a conversation between a user and a coding agent. Write what the user is most \
         likely to ask the agent next, as the user would type it: in the language the user \
         writes in, one line, at most 20 words. It has to follow from the conversation, such as \
         a step the agent named or one still missing. Do not thank, praise or answer the agent. \
         If nothing clearly follows, write {NOTHING}. Write that line alone, and use no \
         tools.\n\n<conversation>\n{conversation}\n</conversation>"
    ))
}

/// The suggestion in a model's answer, or `None` when there is none worth
/// offering. `last` is what the user said last, which is not offered again.
pub fn parse(answer: &str, last: &str) -> Option<String> {
    let mut lines = answer
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"));
    let line = lines.next()?;
    // More than one line is an explanation.
    if lines.next().is_some() {
        return None;
    }
    let line = line
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”'))
        .trim();
    let bare = line.trim_matches(|c: char| !c.is_alphanumeric());
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    };
    if bare.is_empty()
        || bare.eq_ignore_ascii_case(NOTHING)
        || line.chars().count() > MAX_CHARS
        || line.contains(hidden)
        || line.eq_ignore_ascii_case(last.trim())
    {
        return None;
    }
    Some(line.to_string())
}

/// Ask `driver` what the user might say next, and wait. Blocks for as long as
/// [`crate::commit::ask_cheap`] does, so not on the request path.
pub fn generate(
    driver: &dyn AgentDriver,
    worktree: &Path,
    env: &[(String, String)],
    entries: &[TranscriptEntry],
) -> Result<Option<String>> {
    let Some(prompt) = build_prompt(entries, driver.display_name()) else {
        return Ok(None);
    };
    let last = entries
        .iter()
        .rev()
        .find_map(|entry| match &entry.payload {
            TranscriptPayload::User { text } => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or_default();
    let said = crate::commit::ask_cheap(driver, worktree, env, &prompt)?;
    Ok(parse(&said, last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::AgentEvent;

    fn entry(seq: u64, payload: TranscriptPayload) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            at: seq as i64,
            payload,
        }
    }

    #[test]
    fn the_question_holds_both_sides_of_the_conversation() {
        let entries = [
            entry(
                1,
                TranscriptPayload::User {
                    text: "Fix the parser".into(),
                },
            ),
            entry(
                2,
                TranscriptPayload::Agent {
                    event: AgentEvent::TextDelta {
                        text: "Fixed; it has no test yet.".into(),
                    },
                },
            ),
        ];
        let prompt = build_prompt(&entries, "Codex").unwrap();
        assert!(prompt.contains("Fix the parser"), "{prompt}");
        assert!(prompt.contains("it has no test yet"), "{prompt}");
        assert_eq!(build_prompt(&entries[1..], "Codex"), None, "nothing asked");
        assert_eq!(build_prompt(&[], "Codex"), None);
    }

    #[test]
    fn one_line_is_a_suggestion_without_its_quotes() {
        for said in [
            "Add a test for it",
            " \"Add a test for it\"\n",
            "```\nAdd a test for it\n```",
        ] {
            assert_eq!(
                parse(said, "Fix the parser").as_deref(),
                Some("Add a test for it")
            );
        }
        assert_eq!(
            parse("テストも追加して", "直して").as_deref(),
            Some("テストも追加して")
        );
    }

    #[test]
    fn nothing_worth_offering_is_not_offered() {
        for said in [
            "",
            "NONE",
            "None.",
            "…",
            "There are two options.\nThe first is a test.",
            "fix the parser",
            "Add a test\u{202e}",
            &"x".repeat(MAX_CHARS + 1),
        ] {
            assert_eq!(parse(said, "Fix the parser"), None, "{said:?}");
        }
    }
}
