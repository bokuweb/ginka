//! The models of agents that list them only in an open conversation.
//!
//! Such a list cannot be asked for the way a version is: opening a
//! conversation takes seconds, and some agents keep the empty one. So it is
//! kept from what every turn shows anyway, and asked for only while nothing
//! is known ([`ask`]).

use crate::driver::{AgentDriver, ParseState, SeenModels};
use anyhow::Result;
use ginka_protocol::AgentEvent;
use ginka_protocol::provider::ProviderModel;
use rusqlite::{Connection, OptionalExtension as _, params};
use std::io::{BufRead as _, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long an agent is given to open a conversation.
const ASK_TIMEOUT: Duration = Duration::from_secs(40);

/// How long it is given to leave once it has answered.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);

/// What `agent` last said it offers, or `None` if it never has.
pub fn known(conn: &Connection, agent: &str) -> Result<Option<Vec<ProviderModel>>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT models FROM agent_models WHERE agent = ?1",
            [agent],
            |row| row.get(0),
        )
        .optional()?;
    // A list an older build wrote differently is one not known.
    Ok(stored.and_then(|models| serde_json::from_str(&models).ok()))
}

/// Keep what `agent` was seen to offer. Answers whether that changed anything.
pub fn learn(conn: &Connection, agent: &str, seen: SeenModels) -> Result<bool> {
    let before = known(conn, agent)?;
    let models = seen.onto(before.as_deref().unwrap_or_default());
    if before.as_ref() == Some(&models) {
        return Ok(false);
    }
    conn.execute(
        "INSERT INTO agent_models (agent, models) VALUES (?1, ?2)
         ON CONFLICT(agent) DO UPDATE SET models = ?2",
        params![agent, serde_json::to_string(&models)?],
    )?;
    Ok(true)
}

/// Put what the user `added` after what an agent lists. One it has come to
/// list by itself is its own. With `like_default` they get the reasoning
/// levels of the default model.
pub fn add(
    models: &mut Vec<ProviderModel>,
    added: &std::collections::BTreeSet<String>,
    like_default: bool,
) {
    let efforts = models
        .iter()
        .find(|model| model.is_default)
        .or(models.first())
        .filter(|_| like_default)
        .map(|model| model.reasoning_efforts.clone())
        .unwrap_or_default();
    for id in added {
        if models.iter().any(|model| model.id == *id) {
            continue;
        }
        let mut model = ProviderModel::new(id, id).with_reasoning_efforts(efforts.clone());
        model.added = true;
        models.push(model);
    }
}

/// Open a conversation in `cwd` to see what models `driver` offers. Blocks
/// for as long as the agent takes; `None` when it opened none, as one that is
/// signed out does not.
pub fn ask(driver: &dyn AgentDriver, cwd: &Path) -> Option<SeenModels> {
    let mut state = ParseState::default();
    let probe = driver.browse_models(cwd, &mut state)?;
    let mut process = std::process::Command::new(&probe.command.program);
    process.args(&probe.command.args).current_dir(cwd);
    crate::agent::sanitize(&mut process);
    process.envs(probe.command.env.iter().map(|(key, value)| (key, value)));
    let mut child = process
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let (mut stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
    let (sender, lines) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    let mut write = |lines: Vec<String>| {
        lines
            .iter()
            .all(|line| writeln!(stdin, "{line}").is_ok() && stdin.flush().is_ok())
    };
    let deadline = Instant::now() + ASK_TIMEOUT;
    let mut open = write(probe.input);
    while open && state.seen_models.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = lines.recv_timeout(left) else {
            break;
        };
        let events = driver.parse_line(&line, &mut state);
        let refused = events
            .iter()
            .any(|event| matches!(event, AgentEvent::SessionResult { .. }));
        open = write(std::mem::take(&mut state.outbox)) && !refused;
    }

    // Closing its input is how it is told to leave, which lets it put away
    // what it opened; one that stays is stopped.
    drop(stdin);
    let deadline = Instant::now() + LEAVE_TIMEOUT;
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    state.seen_models
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::provider::ProviderOption;

    fn seen(models: Vec<ProviderModel>, current: &str) -> SeenModels {
        SeenModels {
            models,
            current: Some(current.into()),
        }
    }

    #[test]
    fn what_a_later_turn_leaves_out_is_kept() {
        let conn = crate::db::open_in_memory().unwrap();
        assert_eq!(known(&conn, "grok").unwrap(), None);
        let levels = [ProviderOption::new("high", "High")];
        let fast = || ProviderModel::new("fast", "Fast");
        let deep = || ProviderModel::new("deep", "Deep");

        let first = vec![
            fast().as_default(),
            deep().with_reasoning_efforts(levels.clone()),
        ];
        assert!(learn(&conn, "grok", seen(first.clone(), "deep")).unwrap());
        // On the other model, it names neither the default nor the levels.
        assert!(!learn(&conn, "grok", seen(vec![fast(), deep()], "fast")).unwrap());
        assert_eq!(known(&conn, "grok").unwrap(), Some(first));
        // Said about the model in use, it holds; a model gone is gone.
        assert!(learn(&conn, "grok", seen(vec![deep().as_default()], "deep")).unwrap());
        assert_eq!(
            known(&conn, "grok").unwrap(),
            Some(vec![deep().as_default()])
        );
        assert_eq!(known(&conn, "kimi").unwrap(), None);
    }
}
