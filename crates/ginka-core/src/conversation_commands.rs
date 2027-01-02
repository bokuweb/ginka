//! Ginka-owned conversation commands and their durable state.
//!
//! These commands are interpreted before a prompt reaches a provider so the
//! CLI, MCP, and window have the same behavior.

use anyhow::Result;
use ginka_protocol::model::{SideKind, SideOf};
use ginka_protocol::{AgentEvent, SessionId, TranscriptPayload};
use rusqlite::{Connection, OptionalExtension as _};

/// A command Ginka handles itself rather than sending to a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command<'a> {
    /// Set or replace a durable objective.
    Goal(&'a str),
    /// Stop carrying the objective into later turns.
    ClearGoal,
    /// Keep the objective, but start no more turns for it.
    PauseGoal,
    /// Go on starting turns until the objective is met.
    ResumeGoal,
    /// Ask a connected question in a separate session.
    Side(&'a str),
    /// Ask a short, read-only question in a separate session.
    Btw(&'a str),
    /// Run this one turn read-only, asking for a plan rather than changes;
    /// the conversation's own mode applies again to the next.
    Plan(&'a str),
    /// Carry the whole conversation on in a new one, sending what follows
    /// there; empty opens the branch and waits.
    Fork(&'a str),
    /// Start the agent afresh in the same conversation, whose transcript stays
    /// readable; what follows is the first thing it is told.
    Clear(&'a str),
    /// Read the uncommitted changes, or what is named, and report what is
    /// wrong with them; the turn runs read-only.
    Review(&'a str),
    /// Have the agent write the repository's `AGENTS.md`.
    Init(&'a str),
    /// Summarize the agent's context to make room in it.
    Compact,
}

/// What a `/plan` turn is told in front of its prompt.
pub const PLAN_INSTRUCTION: &str = "Plan only, for this turn: read what you need and write an implementation plan — the steps, the files they touch, and how to test them. Do not change any files; this turn runs read-only.";

/// What a `/review` turn is told in front of its prompt.
pub const REVIEW_INSTRUCTION: &str = "Review code, for this turn: read the uncommitted changes of this repository, staged, unstaged and untracked, or what the message below names after /review instead. With nothing uncommitted and nothing named, review what this branch adds to the one it was cut from. Report the bugs and risks you are sure enough to defend, worst first, each with its file and line and how it goes wrong; say so plainly if there are none. Do not change any files; this turn runs read-only.";

/// What an `/init` turn is told in front of its prompt.
pub const INIT_INSTRUCTION: &str = "Write AGENTS.md at the root of this repository for the coding agents that will work in it, or improve the one there is without dropping what people wrote. Read the code first. Cover how to build, run, lint and test, how the code is laid out, and the conventions that reading one file would not show; leave out what is obvious or unverified. Keep it short. Follow anything the message below adds after /init.";

/// Parse only complete command names at the beginning of a message.
pub fn parse(text: &str) -> Option<Command<'_>> {
    let text = text.trim();
    for (prefix, kind) in [
        ("/goal", 0),
        ("/side", 1),
        ("/btw", 2),
        ("/plan", 3),
        ("/fork", 4),
        ("/clear", 5),
        ("/review", 6),
        ("/init", 7),
        ("/compact", 8),
    ] {
        let Some(rest) = text.strip_prefix(prefix) else {
            continue;
        };
        if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let argument = rest.trim();
        return Some(match kind {
            0 if argument == "done" || argument == "clear" => Command::ClearGoal,
            0 if argument == "pause" => Command::PauseGoal,
            0 if argument == "resume" => Command::ResumeGoal,
            0 => Command::Goal(argument),
            1 => Command::Side(argument),
            2 => Command::Btw(argument),
            3 => Command::Plan(argument),
            4 => Command::Fork(argument),
            5 => Command::Clear(argument),
            6 => Command::Review(argument),
            7 => Command::Init(argument),
            _ => Command::Compact,
        });
    }
    None
}

/// How many turns a goal starts by itself before it waits to be resumed: an
/// agent that never says it is done must not run, and cost, forever.
pub const GOAL_TURNS: u32 = 20;

/// The last line of a reply whose goal is met.
const GOAL_MET: &str = "GOAL MET";

/// The last line of a reply that cannot go on without the reader.
const GOAL_BLOCKED: &str = "GOAL BLOCKED";

/// What an agent is told in front of every prompt while a goal is set.
pub fn goal_preamble(objective: &str) -> String {
    format!(
        "The conversation has a durable goal: {objective}\nWork toward this goal on this turn. Report concrete progress and remaining work. When your turn ends you are asked to continue, until the goal is met. Once you have checked that it is met, end your reply with a line that says only {GOAL_MET}. If you cannot go on without the user's answer or help, say what you need and end with a line that says only {GOAL_BLOCKED}."
    )
}

/// Let the goal start turns by itself, or with 0 stop it from doing so.
pub fn set_goal_turns(conn: &Connection, session: &SessionId, turns: u32) -> Result<()> {
    conn.execute(
        "UPDATE session_goals SET turns_left = ?2 WHERE session_id = ?1",
        rusqlite::params![session.0, turns],
    )?;
    Ok(())
}

/// The prompt that carries the goal on after a turn that ended well, or
/// `None` where the conversation should wait: there is no goal, it is met —
/// which forgets it — or blocked, paused, or out of turns.
pub fn continue_goal(conn: &Connection, session: &SessionId) -> Result<Option<String>> {
    if goal(conn, session)?.is_none() {
        return Ok(None);
    }
    if last_reply_ends_with(conn, session, GOAL_MET)? {
        set_goal(conn, session, None)?;
        return Ok(None);
    }
    if last_reply_ends_with(conn, session, GOAL_BLOCKED)? {
        return Ok(None);
    }
    let left: u32 = conn.query_row(
        "SELECT turns_left FROM session_goals WHERE session_id = ?1",
        [&session.0],
        |row| row.get(0),
    )?;
    if left == 0 {
        return Ok(None);
    }
    set_goal_turns(conn, session, left - 1)?;
    let turn = GOAL_TURNS.saturating_sub(left) + 1;
    Ok(Some(format!(
        "Continue toward the goal ({turn} of {GOAL_TURNS})."
    )))
}

/// Whether what the agent said since the last prompt closes with `marker` on
/// a line of its own, whatever Markdown it dressed it in.
fn last_reply_ends_with(conn: &Connection, session: &SessionId, marker: &str) -> Result<bool> {
    let is_marker = |line: &str| {
        line.trim_matches(|c: char| !c.is_alphanumeric())
            .eq_ignore_ascii_case(marker)
    };
    let mut said = Vec::new();
    // Newest first, and only the tail: the line is the last thing said.
    for entry in crate::session::transcript_tail(conn, session, None, 200)?
        .iter()
        .rev()
    {
        match &entry.payload {
            TranscriptPayload::User { .. } => break,
            TranscriptPayload::Agent {
                event: AgentEvent::TextDelta { text },
            } => said.push(text.clone()),
            _ => {}
        }
    }
    // A reply can arrive whole, one message per event, or a few letters at
    // a time.
    let whole_message = said
        .iter()
        .find(|text| !text.trim().is_empty())
        .is_some_and(|text| is_marker(text));
    said.reverse();
    let reply = said.concat();
    let last_line = reply.lines().rfind(|line| !line.trim().is_empty());
    Ok(whole_message || last_line.is_some_and(is_marker))
}

/// Save or clear the objective for a session. It waits to be resumed until
/// [`set_goal_turns`] says otherwise.
pub fn set_goal(conn: &Connection, session: &SessionId, objective: Option<&str>) -> Result<()> {
    conn.execute(
        "INSERT INTO session_goals (session_id, objective) VALUES (?1, ?2)
         ON CONFLICT(session_id) DO UPDATE SET objective = excluded.objective, turns_left = 0",
        rusqlite::params![session.0, objective],
    )?;
    Ok(())
}

/// Read the objective that must accompany later turns.
pub fn goal(conn: &Connection, session: &SessionId) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT objective FROM session_goals WHERE session_id = ?1",
            [&session.0],
            |row| row.get(0),
        )
        .optional()?
        .flatten())
}

/// Record which conversation an aside belongs to.
pub fn link_side(conn: &Connection, child: &SessionId, side: &SideOf) -> Result<()> {
    let kind = match side.kind {
        SideKind::Side => "side",
        SideKind::Btw => "btw",
    };
    conn.execute(
        "INSERT INTO side_sessions (session_id, parent_session_id, kind) VALUES (?1, ?2, ?3)",
        rusqlite::params![child.0, side.session.0, kind],
    )?;
    Ok(())
}

/// Hand a conversation's asides to the one that takes its place.
pub fn move_sides(conn: &Connection, from: &SessionId, to: &SessionId) -> Result<()> {
    conn.execute(
        "UPDATE side_sessions SET parent_session_id = ?2 WHERE parent_session_id = ?1",
        [&from.0, &to.0],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_need_an_exact_leading_name() {
        assert_eq!(parse("/goals x"), None);
        assert_eq!(parse("hello /side x"), None);
        assert_eq!(parse("/goal  ship it"), Some(Command::Goal("ship it")));
        assert_eq!(parse("/goal done"), Some(Command::ClearGoal));
        assert_eq!(parse("/goal pause"), Some(Command::PauseGoal));
        assert_eq!(parse("/goal resume"), Some(Command::ResumeGoal));
        assert_eq!(
            parse("/goal pause the video on blur"),
            Some(Command::Goal("pause the video on blur"))
        );
        assert_eq!(parse("/side why?"), Some(Command::Side("why?")));
        assert_eq!(parse("/btw why?"), Some(Command::Btw("why?")));
        assert_eq!(
            parse("/plan the migration"),
            Some(Command::Plan("the migration"))
        );
        assert_eq!(parse("/planning x"), None);
        assert_eq!(parse("/fork"), Some(Command::Fork("")));
        assert_eq!(parse("/fork try it"), Some(Command::Fork("try it")));
        assert_eq!(parse("/forking"), None);
        assert_eq!(parse("/clear"), Some(Command::Clear("")));
        assert_eq!(parse("/clear next"), Some(Command::Clear("next")));
        assert_eq!(parse("/clearly"), None);
        assert_eq!(parse("/review"), Some(Command::Review("")));
        assert_eq!(parse("/review src"), Some(Command::Review("src")));
        assert_eq!(parse("/init"), Some(Command::Init("")));
        assert_eq!(parse("/compact"), Some(Command::Compact));
        assert_eq!(parse("/compaction"), None);
    }

    #[test]
    fn a_goal_goes_on_until_it_is_met_blocked_paused_or_out_of_turns() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = SessionId("test".into());
        conn.execute(
            "INSERT INTO sessions (id, workspace_id, provider, created_at, updated_at)
             VALUES (?1, 'test', 'claude', 0, 0)",
            [&id.0],
        )
        .unwrap();
        let say = |texts: &[&str]| {
            let prompt = TranscriptPayload::User { text: "go".into() };
            crate::session::append(&conn, &id, &prompt, 0).unwrap();
            for text in texts {
                let event = AgentEvent::TextDelta {
                    text: (*text).into(),
                };
                crate::session::append(&conn, &id, &TranscriptPayload::Agent { event }, 0).unwrap();
            }
        };
        let next = || continue_goal(&conn, &id).unwrap();
        say(&["hello"]);
        assert_eq!(next(), None, "no goal");

        set_goal(&conn, &id, Some("finish")).unwrap();
        assert_eq!(next(), None, "carried, not started");
        set_goal_turns(&conn, &id, GOAL_TURNS).unwrap();
        assert_eq!(
            next().as_deref(),
            Some("Continue toward the goal (1 of 20).")
        );
        say(&["I will say GOAL MET when it is"]);
        assert!(next().is_some(), "talking about it is not saying it");

        say(&["Which database?\n\n**GOAL BLO", "CKED**\n"]);
        assert_eq!(next(), None);
        say(&["Thanks, going on"]);
        assert!(next().is_some(), "an answer carries it on");

        set_goal_turns(&conn, &id, 1).unwrap();
        assert!(next().is_some());
        assert_eq!(next(), None, "out of turns");
        assert!(goal(&conn, &id).unwrap().is_some());

        say(&["All tests pass.", "GOAL MET"]);
        assert_eq!(next(), None);
        assert_eq!(goal(&conn, &id).unwrap(), None, "met, so forgotten");
    }

    #[test]
    fn goal_survives_a_database_read_and_can_be_cleared() {
        let conn = crate::db::open_in_memory().unwrap();
        let id = SessionId("test".into());
        conn.execute(
            "INSERT INTO sessions (id, workspace_id, provider, created_at, updated_at)
             VALUES (?1, 'test', 'codex', 0, 0)",
            [&id.0],
        )
        .unwrap();
        set_goal(&conn, &id, Some("finish")).unwrap();
        assert_eq!(goal(&conn, &id).unwrap().as_deref(), Some("finish"));
        set_goal(&conn, &id, None).unwrap();
        assert_eq!(goal(&conn, &id).unwrap(), None);
    }
}
