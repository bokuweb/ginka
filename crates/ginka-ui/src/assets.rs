//! Asset source.
//!
//! Ours first, the toolkit's second. `gpui-component`'s icon set is broad but
//! not exhaustive — it has no git branch and no paperclip, both of which the
//! design in `docs/ui.md` leans on, and no compose mark for "new chat" — so
//! app-specific icons live here and take precedence over a same-named toolkit
//! asset.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

/// The app's asset source: its own icons first, then `gpui-component`'s.
pub struct Assets;

/// Icons this app ships. Paths match what `Icon::path` is given.
const ICONS: &[(&str, &str)] = &[
    (
        "icons/git-branch.svg",
        include_str!("../../../assets/icons/git-branch.svg"),
    ),
    (
        "icons/trash.svg",
        include_str!("../../../assets/icons/trash.svg"),
    ),
    (
        "icons/index.svg",
        include_str!("../../../assets/icons/index.svg"),
    ),
    (
        "icons/folder-plus.svg",
        include_str!("../../../assets/icons/folder-plus.svg"),
    ),
    (
        "icons/paperclip.svg",
        include_str!("../../../assets/icons/paperclip.svg"),
    ),
    (
        "icons/square-pen.svg",
        include_str!("../../../assets/icons/square-pen.svg"),
    ),
    (
        "icons/agent-cube.svg",
        include_str!("../../../assets/icons/agent-cube.svg"),
    ),
    (
        "icons/agent-orbit.svg",
        include_str!("../../../assets/icons/agent-orbit.svg"),
    ),
    (
        "icons/agent-spark.svg",
        include_str!("../../../assets/icons/agent-spark.svg"),
    ),
    (
        "icons/agent-prompt.svg",
        include_str!("../../../assets/icons/agent-prompt.svg"),
    ),
    (
        "icons/agent-copilot.svg",
        include_str!("../../../assets/icons/agent-copilot.svg"),
    ),
    (
        "icons/agent-grok.svg",
        include_str!("../../../assets/icons/agent-grok.svg"),
    ),
    (
        "icons/agent-kimi.svg",
        include_str!("../../../assets/icons/agent-kimi.svg"),
    ),
    (
        "icons/agent-qwen.svg",
        include_str!("../../../assets/icons/agent-qwen.svg"),
    ),
    (
        "icons/ginka-mark.svg",
        include_str!("../../../assets/brand/ginka-mark.svg"),
    ),
    (
        "icons/logo-claude.svg",
        include_str!("../../../assets/icons/logo-claude.svg"),
    ),
    (
        "icons/logo-codex.svg",
        include_str!("../../../assets/icons/logo-codex.svg"),
    ),
    (
        "icons/logo-gemini.svg",
        include_str!("../../../assets/icons/logo-gemini.svg"),
    ),
    (
        "icons/logo-opencode.svg",
        include_str!("../../../assets/icons/logo-opencode.svg"),
    ),
    (
        "icons/compass.svg",
        include_str!("../../../assets/icons/compass.svg"),
    ),
    (
        "icons/hammer.svg",
        include_str!("../../../assets/icons/hammer.svg"),
    ),
    (
        "icons/list-check.svg",
        include_str!("../../../assets/icons/list-check.svg"),
    ),
    (
        "icons/bug.svg",
        include_str!("../../../assets/icons/bug.svg"),
    ),
    (
        "icons/gauge.svg",
        include_str!("../../../assets/icons/gauge.svg"),
    ),
    (
        "icons/notebook.svg",
        include_str!("../../../assets/icons/notebook.svg"),
    ),
    (
        "icons/file-plus.svg",
        include_str!("../../../assets/icons/file-plus.svg"),
    ),
    (
        "icons/lock.svg",
        include_str!("../../../assets/icons/lock.svg"),
    ),
    (
        "icons/lock-open.svg",
        include_str!("../../../assets/icons/lock-open.svg"),
    ),
    (
        "icons/at-sign.svg",
        include_str!("../../../assets/icons/at-sign.svg"),
    ),
    (
        "icons/quote.svg",
        include_str!("../../../assets/icons/quote.svg"),
    ),
    (
        "icons/git-pull-request.svg",
        include_str!("../../../assets/icons/git-pull-request.svg"),
    ),
    (
        "icons/git-pull-request-draft.svg",
        include_str!("../../../assets/icons/git-pull-request-draft.svg"),
    ),
    (
        "icons/git-merge.svg",
        include_str!("../../../assets/icons/git-merge.svg"),
    ),
    (
        "icons/git-pull-request-closed.svg",
        include_str!("../../../assets/icons/git-pull-request-closed.svg"),
    ),
    (
        "icons/filter.svg",
        include_str!("../../../assets/icons/filter.svg"),
    ),
    (
        "icons/board.svg",
        include_str!("../../../assets/icons/board.svg"),
    ),
    (
        "icons/worktree.svg",
        include_str!("../../../assets/icons/worktree.svg"),
    ),
];

/// Our icons, addressed the way [`gpui_component::Icon::path`] expects.
pub mod icon {
    /// A workspace's branch, beside its name.
    pub const GIT_BRANCH: &str = "icons/git-branch.svg";
    /// Taking something away for good.
    pub const TRASH: &str = "icons/trash.svg";
    /// The index a workspace is searched by meaning with.
    pub const INDEX: &str = "icons/index.svg";
    /// Adding a folder to a project.
    pub const FOLDER_PLUS: &str = "icons/folder-plus.svg";
    /// Attaching a file to the composer.
    pub const PAPERCLIP: &str = "icons/paperclip.svg";
    /// The compose mark on "new chat": a page with a pen on it, which is what
    /// every other agent client uses for the same thing.
    pub const SQUARE_PEN: &str = "icons/square-pen.svg";
    /// Gemini's glyph in agent rows.
    pub const AGENT_CUBE: &str = "icons/agent-cube.svg";
    /// Codex's glyph in agent rows.
    pub const AGENT_ORBIT: &str = "icons/agent-orbit.svg";
    /// Claude's glyph in agent rows.
    pub const AGENT_SPARK: &str = "icons/agent-spark.svg";
    /// OpenCode's glyph in agent rows.
    pub const AGENT_PROMPT: &str = "icons/agent-prompt.svg";
    /// GitHub Copilot's glyph, in agent rows and where providers are chosen.
    pub const AGENT_COPILOT: &str = "icons/agent-copilot.svg";
    /// Grok's glyph, in agent rows and where providers are chosen.
    pub const AGENT_GROK: &str = "icons/agent-grok.svg";
    /// Kimi Code's glyph, in agent rows and where providers are chosen.
    pub const AGENT_KIMI: &str = "icons/agent-kimi.svg";
    /// Qwen Code's glyph, in agent rows and where providers are chosen.
    pub const AGENT_QWEN: &str = "icons/agent-qwen.svg";
    /// An agent without a mark of its own here (the component library's).
    pub const AGENT_OTHER: &str = "icons/bot.svg";
    /// Ginka's own mark, one colour and tinted by the caller.
    pub const GINKA_MARK: &str = "icons/ginka-mark.svg";
    /// Each provider's own mark, where the reader is choosing between
    /// vendors rather than scanning rows: the model picker's provider rail and
    /// its chip. Drawn here, single-colour, and tinted by the caller.
    pub const LOGO_CLAUDE: &str = "icons/logo-claude.svg";
    /// OpenAI Codex's mark.
    pub const LOGO_CODEX: &str = "icons/logo-codex.svg";
    /// Google Gemini's mark.
    pub const LOGO_GEMINI: &str = "icons/logo-gemini.svg";
    /// OpenCode's mark.
    pub const LOGO_OPENCODE: &str = "icons/logo-opencode.svg";
    /// The four marks on the home screen's starters, one per kind of first
    /// question: explore, build, review, fix.
    pub const COMPASS: &str = "icons/compass.svg";
    /// The "build" starter.
    pub const HAMMER: &str = "icons/hammer.svg";
    /// Three lines, each shorter: narrowing the session list.
    pub const FILTER: &str = "icons/filter.svg";
    /// The "review" starter.
    pub const LIST_CHECK: &str = "icons/list-check.svg";
    /// The "fix" starter.
    pub const BUG: &str = "icons/bug.svg";
    /// The Reports surface: how close each login is to its wall.
    pub const GAUGE: &str = "icons/gauge.svg";
    /// Notes, in the sidebar.
    pub const NOTEBOOK: &str = "icons/notebook.svg";
    /// A new note.
    pub const FILE_PLUS: &str = "icons/file-plus.svg";
    /// Access modes: a closed lock for asking first, an open one for none.
    pub const LOCK: &str = "icons/lock.svg";
    /// The access mode that asks for nothing.
    pub const LOCK_OPEN: &str = "icons/lock-open.svg";
    /// Quoting a message into the composer: a bar beside the lines it quotes.
    pub const QUOTE: &str = "icons/quote.svg";
    /// Citing a message in another conversation.
    pub const AT_SIGN: &str = "icons/at-sign.svg";
    /// A workspace's pull request, one mark per state: open, draft, merged
    /// and closed.
    pub const GIT_PULL_REQUEST: &str = "icons/git-pull-request.svg";
    /// A draft pull request.
    pub const GIT_PULL_REQUEST_DRAFT: &str = "icons/git-pull-request-draft.svg";
    /// A merged pull request.
    pub const GIT_MERGE: &str = "icons/git-merge.svg";
    /// A pull request closed without merging.
    pub const GIT_PULL_REQUEST_CLOSED: &str = "icons/git-pull-request-closed.svg";
    /// The agents board, in the sidebar: three columns of cards.
    pub const BOARD: &str = "icons/board.svg";
    /// A linked worktree, on its row and on the way to make one: a checkout
    /// with others hanging from it.
    pub const WORKTREE: &str = "icons/worktree.svg";
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, contents)) = ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(contents.as_bytes())));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut listed: Vec<SharedString> = ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect();
        listed.extend(gpui_component_assets::Assets.list(path)?);
        Ok(listed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_icons_take_precedence_and_load() {
        let loaded = Assets
            .load(icon::GIT_BRANCH)
            .unwrap()
            .expect("icon present");
        assert!(String::from_utf8_lossy(&loaded).contains("<svg"));
    }

    #[test]
    fn unknown_paths_fall_through_to_the_toolkit() {
        // The toolkit ships this one; we do not.
        assert!(Assets.load("icons/plus.svg").unwrap().is_some());
    }

    #[test]
    fn every_declared_icon_constant_resolves() {
        for path in [
            icon::GIT_BRANCH,
            icon::PAPERCLIP,
            icon::AGENT_CUBE,
            icon::AGENT_ORBIT,
            icon::AGENT_SPARK,
            icon::AGENT_PROMPT,
            icon::AGENT_COPILOT,
            icon::AGENT_GROK,
            icon::AGENT_KIMI,
            icon::AGENT_QWEN,
            icon::GINKA_MARK,
            icon::LOGO_CLAUDE,
            icon::LOGO_CODEX,
            icon::LOGO_GEMINI,
            icon::LOGO_OPENCODE,
            icon::COMPASS,
            icon::HAMMER,
            icon::LIST_CHECK,
            icon::BUG,
            icon::NOTEBOOK,
            icon::FILE_PLUS,
            icon::FOLDER_PLUS,
            icon::INDEX,
            icon::TRASH,
            icon::LOCK,
            icon::LOCK_OPEN,
            icon::QUOTE,
            icon::AT_SIGN,
            icon::WORKTREE,
        ] {
            assert!(
                ICONS.iter().any(|(name, _)| *name == path),
                "{path} is not embedded"
            );
        }
    }
}
