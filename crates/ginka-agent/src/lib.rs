//! Ginka's built-in coding agent.
//!
//! For someone who has an OpenAI API key and no agent CLI. It is a program of
//! its own that speaks the Agent Client Protocol over stdio, so the daemon
//! drives it exactly as it drives every other agent: the same supervisor,
//! the same permission cards, the same transcript.
//!
//! The turn itself — the loop, its budgets, compaction, and putting a
//! conversation right after a crash — is `kirin-core`'s. What is here is what
//! that engine leaves to its host: the model ([`openai`]), the tools
//! ([`tools`]), where a conversation is kept ([`session`]), where the key is
//! kept ([`key`]), and the protocol ([`acp`]).

pub mod acp;
pub mod http;
pub mod images;
pub mod key;
pub mod mcp;
pub mod openai;
pub mod session;
pub mod tools;

use std::path::PathBuf;

/// The variable naming the directory one login is kept in.
pub const HOME_VARIABLE: &str = "GINKA_AGENT_HOME";

/// The directory this agent keeps its login and conversations in:
/// `GINKA_AGENT_HOME`, or `agent` in Ginka's own state directory.
pub fn home() -> anyhow::Result<PathBuf> {
    if let Some(home) = std::env::var_os(HOME_VARIABLE).filter(|home| !home.is_empty()) {
        return Ok(PathBuf::from(home));
    }
    let root = match std::env::var_os("GINKA_HOME").filter(|home| !home.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => dirs::home_dir()
            .ok_or_else(|| anyhow::anyhow!("no home directory; set {HOME_VARIABLE}"))?
            .join(".ginka"),
    };
    Ok(root.join("agent"))
}
