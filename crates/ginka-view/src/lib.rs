//! View models that need no toolkit.
//!
//! What a transcript looks like once folded is the same in a window and in a
//! terminal; only the drawing differs. It lives here, below `ginka-ui`, because
//! that crate links GPUI and the `ginka` command must not.

// English is the fallback, as in every crate that shows a string.
rust_i18n::i18n!("../../locales", fallback = "en");

pub mod file_links;
pub mod transcript;
