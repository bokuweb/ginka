//! Ginka's domain layer.
//!
//! Everything here must be testable without opening a window: the GPUI app is
//! a viewport onto this crate, and the daemon is its long-running host. If a
//! piece of logic needs a `Window` to be exercised, it is in the wrong crate.

#![deny(missing_docs)]

pub mod account;
pub mod acp_registry;
pub mod agent;
pub mod agent_models;
pub mod agent_updates;
pub mod approval;
pub mod attachment;
pub mod attribution;
pub mod blob;
pub mod browser;
pub mod browser_calls;
pub mod browser_history;
pub mod checkpoint;
pub mod checks;
pub mod chrome_cookies;
pub mod citations;
pub mod cleanup;
pub mod cli_sessions;
pub mod clone;
pub mod commands;
pub mod comments;
pub mod commit;
pub mod commit_failure;
pub mod composer;
pub mod conflicts;
pub mod connector;
pub mod conversation_commands;
pub mod crash;
pub mod cron;
pub mod daemon;
pub mod db;
pub mod diff;
pub mod driver;
pub mod events;
pub mod external_editor;
pub mod file_mentions;
pub mod files;
pub mod git;
pub mod handoff;
pub mod hosts;
pub mod i18n;
pub mod image_diff;
pub mod links;
pub mod logging;
pub mod lsp;
pub mod machine;
pub mod mcp;
pub mod mcp_inventory;
pub mod model_mentions;
pub mod notes;
mod parallel;
pub mod paths;
pub mod pr_details;
pub mod pr_watch;
pub mod project;
pub mod pull_requests;
pub mod quick_commands;
pub mod registry;
pub mod repositories;
pub mod repro;
pub mod review;
pub mod service;
pub mod session;
pub mod settings;
pub mod setup;
pub mod setup_trust;
pub mod similar;
pub mod skill_calls;
pub mod skills;
pub mod stack;
pub mod suggestion;
pub mod terminal;
pub mod tickets;
pub mod tool_path;
pub mod tools;
pub mod usage;
pub mod worktree_include;

pub use paths::Paths;
