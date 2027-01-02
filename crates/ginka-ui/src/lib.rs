//! Design tokens, assets and view models.
//!
//! Everything the UI needs that is *not* a deeply nested render chain lives
//! here, so it can carry unit tests. The binary crate keeps only the views:
//! `rustc` overflows its stack expanding `#[test]` in a crate that also holds
//! the toolkit's builder chains, so the split is load-bearing, not cosmetic.

#![deny(missing_docs)]

// The strings live in the workspace's own `locales/`, shared by every crate
// that shows one. English is the fallback, so a key a translator has not
// reached yet still renders as words.
rust_i18n::i18n!("../../locales", fallback = "en");

pub mod accounts;
pub mod assets;
pub mod board;
pub mod branches;
pub mod browser;
pub mod checks;
pub mod chrome;
pub mod comment_range;
pub mod commit_selection;
pub mod composer;
pub mod daemon_settings;
pub mod diff_filter;
pub mod dock;
pub mod editor;
pub mod fan_out;
pub mod field;
pub mod file_explorer;
pub mod file_search;
pub mod file_tree;
pub mod folders;
pub mod graph;
pub mod handoff;
pub mod home;
pub mod hosts;
pub mod image_preview;
pub mod image_viewport;
pub mod keymap;
pub mod layout;
pub mod links;
pub mod markup;
pub mod math;
pub mod mcp_servers;
pub mod mentions;
pub mod models;
pub mod motion;
pub mod moving;
pub mod navigation;
pub mod notes;
pub mod notify;
pub mod palette;
pub mod popout;
pub mod provider_settings;
pub mod pull_request_mentions;
pub mod question_form;
pub mod refresh;
pub mod reports;
pub mod resume;
pub mod scheduled;
pub mod search;
pub mod seen;
pub mod session_list;
pub mod setup;
pub mod side_chat;
pub mod skills;
pub mod snooze;
pub mod split_diff;
pub mod stack;
pub mod surface;
pub mod tabs;
pub mod terminal;
pub mod theme;
pub mod themes;
pub mod work;
pub mod workspace;

/// Folding a transcript, shared with the terminal client, which cannot link
/// this crate's toolkit.
pub use ginka_view::transcript;

pub use assets::Assets;
pub use layout::{Layout, Panel};
pub use theme::{Mode, Tokens};
pub use transcript::{
    Activity, Block, Reveal, Transcript, command_being_typed, complete_command, complete_mention,
    following, mention_being_typed, settled,
};
