//! What the user said an agent may always do in a project.
//!
//! An approval is remembered for exactly what the card showed: one command,
//! whole, or one of Ginka's own tools. Nothing is matched by prefix or
//! pattern, because `cargo test` and `cargo test && something else` start the
//! same way. It holds for one project and one agent, and a person gives it and
//! takes it back; an agent cannot.

use anyhow::Result;
use ginka_protocol::ProjectName;
use ginka_protocol::model::{ApprovalKind, StandingApproval};
use rusqlite::Connection;

/// The choice added to a card whose answer can be remembered.
pub const ALWAYS: &str = "Always allow in this project";

/// The longest command that can be remembered. A card cuts a longer one, and
/// nobody can allow for good what they were not shown.
pub const LONGEST: usize = 400;

/// Where an approval holds: one agent in one project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    /// The project the session works in.
    pub project: ProjectName,
    /// The provider id of the agent asking.
    pub agent: String,
}

/// What an agent asks to do, in the form it is remembered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// What kind of thing it is.
    pub kind: ApprovalKind,
    /// The command as sent, or the tool's name.
    pub text: String,
}

impl Subject {
    /// A command, when it is one a card shows whole.
    pub fn command(text: &str) -> Option<Self> {
        (!text.trim().is_empty() && text.chars().count() <= LONGEST).then(|| Self {
            kind: ApprovalKind::Command,
            text: text.to_string(),
        })
    }

    /// One of Ginka's own tools, whatever it is called with. The one that
    /// answers other agents' questions is always asked about: remembered, it
    /// would let an agent approve in the user's place.
    ///
    /// Called on another machine it is another thing: what was allowed here
    /// was not allowed there, so `host` is part of what is remembered.
    pub fn own_tool(name: &str, host: Option<&serde_json::Value>) -> Option<Self> {
        if !name.starts_with("ginka_") || name == "ginka_session_respond" {
            return None;
        }
        Some(Self {
            kind: ApprovalKind::Tool,
            text: match host {
                None => name.to_string(),
                Some(host) => format!("{name} on {}", host.as_str()?),
            },
        })
    }
}

/// The column's word for a kind.
fn kind_name(kind: ApprovalKind) -> &'static str {
    match kind {
        ApprovalKind::Command => "command",
        ApprovalKind::Tool => "tool",
    }
}

/// Remember an approval. Saying it twice is the same as once.
pub fn remember(conn: &Connection, scope: &Scope, subject: &Subject, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO standing_approvals (project, agent, kind, subject, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT DO NOTHING",
        rusqlite::params![
            scope.project.0,
            scope.agent,
            kind_name(subject.kind),
            subject.text,
            now
        ],
    )?;
    Ok(())
}

/// Whether the user has allowed exactly this, here, for this agent.
pub fn is_allowed(conn: &Connection, scope: &Scope, subject: &Subject) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM standing_approvals
          WHERE project = ?1 AND agent = ?2 AND kind = ?3 AND subject = ?4)",
        rusqlite::params![
            scope.project.0,
            scope.agent,
            kind_name(subject.kind),
            subject.text
        ],
        |row| row.get(0),
    )?)
}

/// What is remembered, by project and then oldest first.
pub fn list(conn: &Connection, project: Option<&ProjectName>) -> Result<Vec<StandingApproval>> {
    let mut statement = conn.prepare(
        "SELECT id, project, agent, kind, subject, created_at FROM standing_approvals
          WHERE ?1 IS NULL OR project = ?1
          ORDER BY project, id",
    )?;
    let rows = statement.query_map([project.map(|project| &project.0)], |row| {
        Ok(StandingApproval {
            id: row.get(0)?,
            project: ProjectName(row.get(1)?),
            agent: row.get(2)?,
            kind: match row.get::<_, String>(3)?.as_str() {
                "tool" => ApprovalKind::Tool,
                _ => ApprovalKind::Command,
            },
            subject: row.get(4)?,
            created_at: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Take one approval back. `false` when there is none with that id.
pub fn forget(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn.execute("DELETE FROM standing_approvals WHERE id = ?1", [id])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_approval_holds_for_exactly_what_was_allowed_and_where() {
        let conn = crate::db::open_in_memory().unwrap();
        for name in ["comet", "drift"] {
            conn.execute(
                "INSERT INTO projects (name, path, default_branch) VALUES (?1, ?1, 'main')",
                [name],
            )
            .unwrap();
        }
        let scope = |project: &str, agent: &str| Scope {
            project: ProjectName(project.into()),
            agent: agent.into(),
        };
        let here = scope("comet", "claude");
        let test = Subject::command("cargo test").unwrap();
        remember(&conn, &here, &test, 1).unwrap();
        remember(&conn, &here, &test, 2).unwrap();

        let allowed = |scope: &Scope, subject: &Subject| is_allowed(&conn, scope, subject).unwrap();
        assert!(allowed(&here, &test));
        for other in [
            "cargo test && rm -rf ~",
            "cargo test ",
            "cargo  test",
            "CARGO TEST",
            "cargo",
        ] {
            assert!(
                !allowed(&here, &Subject::command(other).unwrap()),
                "{other}"
            );
        }
        assert!(!allowed(&scope("drift", "claude"), &test));
        assert!(!allowed(&scope("comet", "codex"), &test));

        let listed = list(&conn, Some(&here.project)).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(
            list(&conn, Some(&ProjectName("drift".into())))
                .unwrap()
                .is_empty()
        );
        assert!(forget(&conn, listed[0].id).unwrap());
        assert!(!forget(&conn, listed[0].id).unwrap());
        assert!(!allowed(&here, &test));

        remember(&conn, &here, &test, 3).unwrap();
        conn.execute("DELETE FROM projects WHERE name = 'comet'", [])
            .unwrap();
        assert!(
            list(&conn, None).unwrap().is_empty(),
            "gone with its project"
        );
    }

    #[test]
    fn only_what_a_card_shows_whole_can_be_remembered() {
        assert!(Subject::command(&"x".repeat(LONGEST)).is_some());
        assert!(Subject::command(&"x".repeat(LONGEST + 1)).is_none());
        assert!(Subject::command("  ").is_none());
        assert!(Subject::own_tool("ginka_session_start", None).is_some());
        assert!(Subject::own_tool("ginka_session_respond", None).is_none());
        assert!(Subject::own_tool("delete_repository", None).is_none());
    }

    #[test]
    fn allowing_a_tool_here_does_not_allow_it_on_another_machine() {
        let on = |host: serde_json::Value| Subject::own_tool("ginka_session_start", Some(&host));
        let here = Subject::own_tool("ginka_session_start", None);
        let there = on("gaming-pc".into());
        assert!(there.is_some());
        assert_ne!(there, here);
        assert_ne!(there, on("nas".into()));
        // Not something the bridge takes, so not something to remember.
        assert_eq!(on(7.into()), None);
    }
}
