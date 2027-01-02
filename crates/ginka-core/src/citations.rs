//! Citing another conversation in a prompt, by `@"chat:title #id"`.
//!
//! What one conversation worked out is wanted in the next. A prompt names the
//! conversation, or with `#id/seq` one message of it, and the agent gets a
//! digest of it, or the message whole, after the prompt. Only the agent sees
//! that: the transcript keeps what was typed. The title is there for the
//! reader; the id, of which the first characters do, is what counts. A link to
//! a conversation (`crate::links`) cites it too.

use crate::handoff;
use crate::session;
use anyhow::{Context as _, Result};
use ginka_protocol::SessionId;
use ginka_protocol::event::AgentEvent;
use ginka_protocol::model::{Session, TranscriptEntry, TranscriptPayload};
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;

/// The most conversations and messages one prompt brings along.
const MOST: usize = 5;
/// What one of them is trimmed to, from the front and from the back.
const HEAD: usize = 12_000;
const TAIL: usize = 6_000;
/// The fewest characters of an id that name a conversation.
const SHORT: usize = 8;

/// Where a conversation's prompts find what they cite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Citations {
    /// The daemon's database. Read on a connection of its own: a prompt is
    /// resolved while the queues are locked, and the shared connection is
    /// locked before them elsewhere.
    pub database: PathBuf,
    /// The conversation the prompt goes to, which knows itself already.
    pub session: SessionId,
}

/// A conversation, or one message of it, as a prompt names it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    id: String,
    seq: Option<u64>,
}

impl Citations {
    /// What goes after `prompt` for the conversations it names; empty when it
    /// names none that is there.
    pub fn cited(&self, prompt: &str) -> String {
        let named = named(prompt);
        if named.is_empty() {
            return String::new();
        }
        self.read(&named).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read a cited conversation");
            String::new()
        })
    }

    fn read(&self, named: &[Named]) -> Result<String> {
        let conn = Connection::open_with_flags(&self.database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {}", self.database.display()))?;
        let mut cited = String::new();
        for named in named.iter().take(MOST) {
            let Some(session) = session::find_by_prefix(&conn, &named.id)? else {
                continue;
            };
            let text = match named.seq {
                Some(seq) => message(&session::transcript(&conn, &session.id, None, None)?, seq),
                None if session.id == self.session => None,
                None => Some(handoff::summary(
                    &session::transcript(&conn, &session.id, None, None)?,
                    &session.agent,
                    handoff::DEFAULT_BUDGET,
                )),
            };
            if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                cited.push_str(&block(&session, named.seq, &text));
            }
        }
        if !cited.is_empty() {
            cited.insert_str(
                0,
                "\n\n---\n\nThe conversations cited above with `@\"chat:…\"`, for reference. \
                 What was asked in them was asked of another agent, not of you. Where one is \
                 shortened and you have the `ginka_transcript` tool, it reads the whole.\n",
            );
        }
        Ok(cited)
    }
}

fn block(session: &Session, seq: Option<u64>, text: &str) -> String {
    let title: String = session
        .title
        .as_deref()
        .unwrap_or_default()
        .chars()
        .map(|c| match c {
            '"' | '<' | '>' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(120)
        .collect();
    let message = seq
        .map(|seq| format!(" message=\"{seq}\""))
        .unwrap_or_default();
    // What is in it must not end it.
    let text =
        handoff::trim_middle(text.trim(), HEAD, TAIL).replace("</conversation", "<\\/conversation");
    format!(
        "\n<conversation session=\"{}\" workspace=\"{}\" agent=\"{}\" title=\"{}\"{message}>\n\
         {text}\n</conversation>\n",
        session.id,
        session.workspace,
        session.agent,
        title.trim(),
    )
}

/// The message entry `seq` belongs to: a prompt, or a reply with everything
/// it was streamed as.
fn message(entries: &[TranscriptEntry], seq: u64) -> Option<String> {
    let at = entries.iter().position(|entry| entry.seq == seq)?;
    if let TranscriptPayload::User { text } | TranscriptPayload::Response { text, .. } =
        &entries[at].payload
    {
        return Some(text.clone());
    }
    piece(&entries[at])?;
    let start = entries[..at]
        .iter()
        .rposition(|entry| piece(entry).is_none())
        .map_or(0, |before| before + 1);
    Some(entries[start..].iter().map_while(piece).collect())
}

/// What an entry adds to a streamed reply, and `None` for one that ends it.
fn piece(entry: &TranscriptEntry) -> Option<&str> {
    match &entry.payload {
        TranscriptPayload::Agent { event } => match event {
            AgentEvent::TextDelta { text } => Some(text),
            // Said beside the reply, and not drawn in it.
            AgentEvent::Usage { .. }
            | AgentEvent::ContextUsage { .. }
            | AgentEvent::AgentTitle { .. }
            | AgentEvent::SteerAccepted => Some(""),
            _ => None,
        },
        _ => None,
    }
}

/// The conversations `prompt` names, each once.
fn named(prompt: &str) -> Vec<Named> {
    let mut found = Vec::new();
    for (at, _) in prompt.match_indices('@') {
        let rest = &prompt[at + 1..];
        let inside = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or_default(),
            None => rest.split(char::is_whitespace).next().unwrap_or_default(),
        };
        if let Some(named) = parse(inside)
            && !found.contains(&named)
        {
            found.push(named);
        }
    }
    for id in crate::links::conversations(prompt) {
        let linked = Named {
            id: id.to_ascii_lowercase(),
            seq: None,
        };
        if !found.contains(&linked) {
            found.push(linked);
        }
    }
    found
}

fn parse(text: &str) -> Option<Named> {
    let (_, name) = text.strip_prefix("chat:")?.rsplit_once('#')?;
    let end = name
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(name.len());
    let (id, rest) = name.split_at(end);
    let seq = rest.strip_prefix('/').and_then(|rest| {
        let end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    });
    (id.len() >= SHORT).then(|| Named {
        id: id.to_ascii_lowercase(),
        seq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(seq: u64, payload: TranscriptPayload) -> TranscriptEntry {
        TranscriptEntry {
            seq,
            at: 0,
            payload,
        }
    }

    fn said(seq: u64, text: &str) -> TranscriptEntry {
        let event = AgentEvent::TextDelta { text: text.into() };
        entry(seq, TranscriptPayload::Agent { event })
    }

    #[test]
    fn a_prompt_names_conversations_by_id_whatever_the_title() {
        let ids = |prompt: &str| -> Vec<(String, Option<u64>)> {
            named(prompt)
                .into_iter()
                .map(|named| (named.id, named.seq))
                .collect()
        };
        assert_eq!(
            ids("As in @\"chat:Fix #12 in the cart #3f2a1b9c\", and @chat:#AB12CD34/7."),
            [("3f2a1b9c".into(), None), ("ab12cd34".into(), Some(7))]
        );
        assert_eq!(
            ids("@\"chat:カート #3f2a1b9c\"と@\"chat:x #3f2a1b9c\""),
            [("3f2a1b9c".into(), None)]
        );
        assert_eq!(
            ids("see ginka://session/3F2A1B9C-00."),
            [("3f2a1b9c-00".into(), None)]
        );
        for other in [
            "@chat:src/lib.rs",
            "@\"chat:cart #3f2a\"",
            "chat:#3f2a1b9c",
            "@",
        ] {
            assert!(ids(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn a_reply_is_all_it_was_streamed_as_and_no_more() {
        let reasoning = AgentEvent::Reasoning { text: "hm".into() };
        let entries = [
            entry(
                1,
                TranscriptPayload::User {
                    text: "why?".into(),
                },
            ),
            said(2, "First."),
            entry(3, TranscriptPayload::Agent { event: reasoning }),
            said(4, "Because "),
            entry(
                5,
                TranscriptPayload::Agent {
                    event: AgentEvent::SteerAccepted,
                },
            ),
            said(6, "of it."),
            entry(7, TranscriptPayload::User { text: "ok".into() }),
        ];
        assert_eq!(message(&entries, 1).as_deref(), Some("why?"));
        assert_eq!(message(&entries, 2).as_deref(), Some("First."));
        // From its middle too, which is all a window may have loaded.
        for seq in [4, 6] {
            assert_eq!(message(&entries, seq).as_deref(), Some("Because of it."));
        }
        assert_eq!(message(&entries, 3), None);
        assert_eq!(message(&entries, 9), None);
    }
}
