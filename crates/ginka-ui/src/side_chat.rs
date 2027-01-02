//! What an aside shows over the conversation it was asked from:
//! `docs/ui.md` §3.3.
//!
//! An aside is read in passing, so its card carries the words and leaves the
//! rest — reasoning, tool output, turn boundaries — to the whole conversation.

use crate::transcript::{Block, Transcript};
use ginka_protocol::SessionId;
use ginka_protocol::model::{Session, SessionState, SideKind};

/// One thing an aside's card draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line<'a> {
    /// What the reader asked.
    Asked(&'a str),
    /// What the agent answered, as Markdown.
    Answered(&'a str),
    /// The agent wants an answer or an approval, which its card is given in
    /// the whole conversation.
    Waiting(&'a str),
    /// The turn did not end well.
    Failed(Option<&'a str>),
}

/// What the card of an aside says, oldest first.
pub fn lines(transcript: &Transcript) -> Vec<Line<'_>> {
    transcript
        .blocks()
        .iter()
        .filter_map(|block| match block {
            Block::User { text } => Some(Line::Asked(text)),
            Block::Assistant { text } if !text.trim().is_empty() => Some(Line::Answered(text)),
            Block::Question {
                question,
                answered: false,
                ..
            } => Some(Line::Waiting(question)),
            Block::Plan {
                plan,
                answered: false,
                ..
            } => Some(Line::Waiting(plan)),
            Block::Outcome {
                state: SessionState::Failed,
                summary,
            } => Some(Line::Failed(summary.as_deref())),
            _ => None,
        })
        .collect()
}

/// The conversation `session` is an aside to, and which kind of aside it is.
pub fn belongs_to<'a>(
    sessions: &'a [Session],
    session: &SessionId,
) -> Option<(&'a SessionId, SideKind)> {
    let side = sessions
        .iter()
        .find(|listed| &listed.id == session)?
        .side_of
        .as_ref()?;
    Some((&side.session, side.kind))
}

/// Whether choosing `session` opens its card over the conversation on screen
/// rather than going to it: it is that conversation's own aside.
pub fn opens_over(session: &Session, shown: Option<&SessionId>) -> bool {
    session
        .side_of
        .as_ref()
        .is_some_and(|side| Some(&side.session) == shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::event::AgentEvent;
    use ginka_protocol::model::{SideOf, TranscriptEntry, TranscriptPayload};

    fn transcript(payloads: Vec<TranscriptPayload>) -> Transcript {
        let mut transcript = Transcript::new();
        for (at, payload) in payloads.into_iter().enumerate() {
            transcript.apply(&TranscriptEntry {
                seq: at as u64 + 1,
                at: 0,
                payload,
            });
        }
        transcript
    }

    fn agent(event: AgentEvent) -> TranscriptPayload {
        TranscriptPayload::Agent { event }
    }

    #[test]
    fn a_card_keeps_the_words_and_drops_the_work() {
        let aside = transcript(vec![
            TranscriptPayload::User {
                text: "What is a token?".into(),
            },
            agent(AgentEvent::Reasoning {
                text: "thinking".into(),
            }),
            agent(AgentEvent::TextDelta {
                text: "A piece ".into(),
            }),
            agent(AgentEvent::TextDelta {
                text: "of text.".into(),
            }),
        ]);
        assert_eq!(
            lines(&aside),
            [
                Line::Asked("What is a token?"),
                Line::Answered("A piece of text.")
            ]
        );
    }

    fn session(id: &str, side_of: Option<&str>) -> Session {
        Session {
            id: SessionId(id.into()),
            workspace: ginka_protocol::WorkspaceId("comet/harbor".into()),
            agent: "claude".into(),
            account: ginka_protocol::AccountId("claude".into()),
            model: None,
            reasoning_effort: None,
            service_tier: None,
            state: SessionState::Idle,
            title: None,
            summary: None,
            vendor_session_id: None,
            access_mode: Default::default(),
            origin: None,
            side_of: side_of.map(|parent| SideOf {
                session: SessionId(parent.into()),
                kind: SideKind::Btw,
            }),
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn an_aside_opens_over_its_own_conversation_only() {
        let sessions = [session("main", None), session("aside", Some("main"))];
        let main = SessionId("main".into());
        let aside = SessionId("aside".into());
        assert_eq!(belongs_to(&sessions, &aside), Some((&main, SideKind::Btw)));
        assert_eq!(belongs_to(&sessions, &main), None);
        assert!(opens_over(&sessions[1], Some(&main)));
        assert!(!opens_over(&sessions[1], Some(&aside)));
        assert!(!opens_over(&sessions[1], None));
        assert!(!opens_over(&sessions[0], Some(&main)));
    }
}
