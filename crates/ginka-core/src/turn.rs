//! What a session's record adds to each of its turns.
//!
//! A turn starts from two places: a message sent to an idle session, and a
//! follow-up the supervisor takes off the queue when the turn before it ends.
//! Both apply the record here, so a follow-up that had to wait runs under the
//! same options, and is told the same things, as one that did not.

use crate::driver::SessionSpec;
use crate::{conversation_commands, session};
use anyhow::Result;
use ginka_protocol::model::Session;
use rusqlite::Connection;

/// Bring `spec` up to date with `stored`: the options chosen for later turns
/// and what the agent is told in front of the prompt.
///
/// The access mode is the one the conversation was started in: a resume that
/// widened it would be the change `docs/roadmap.md` §3.3 N2 reserves for a
/// new session.
pub fn apply_record(conn: &Connection, stored: &Session, spec: SessionSpec) -> Result<SessionSpec> {
    Ok(spec
        .with_model(stored.model.clone())
        .with_reasoning_effort(stored.reasoning_effort.clone())
        .with_service_tier(stored.service_tier.clone())
        .with_access_mode(stored.access_mode)
        .with_preamble(preamble(conn, stored)?))
}

/// What goes in front of the next prompt, for the agent's eyes only.
///
/// What a conversation moved from another agent still owes it comes first,
/// and only while the agent has no thread of its own to have read it in. An
/// active goal follows, on every turn.
fn preamble(conn: &Connection, stored: &Session) -> Result<Option<String>> {
    let handoff = match stored.vendor_session_id {
        None => session::handoff(conn, &stored.id)?,
        Some(_) => None,
    };
    let goal = conversation_commands::goal(conn, &stored.id)?;
    let parts: Vec<String> = handoff
        .into_iter()
        .chain(goal.as_deref().map(goal_preamble))
        .collect();
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
}

/// How an agent is told of the conversation's `/goal`.
pub fn goal_preamble(objective: &str) -> String {
    format!(
        "The conversation has a durable goal: {objective}\nWork toward this goal on this turn. Report concrete progress and remaining work. The goal stays active until the user sends /goal done."
    )
}
