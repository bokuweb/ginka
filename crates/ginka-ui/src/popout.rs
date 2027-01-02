//! A workspace in a window of its own.
//!
//! One window at a time holds a workspace. Its draft, the size of its
//! terminals and its browser each have one owner, so a second view of it would
//! write over the first. The main window holds all that were not taken out of
//! it, and a window of its own holds one and nothing else.

use crate::layout::Panel;
use crate::palette::{Command, Entry, RowAction};
use ginka_protocol::WorkspaceId;
use gpui::{Bounds, Pixels, Size, point, px, size};
use std::collections::HashSet;

/// The size a window of its own opens at: a conversation with one panel.
pub const SIZE: Size<Pixels> = size(px(1040.), px(820.));
/// The narrowest it gets. It has no sidebar to make room for.
pub const MIN_WIDTH: Pixels = px(480.);
/// How far each further one is put from the last, so none hides another.
const STEP: f32 = 28.;
/// After this many they start again from the first one's place.
const STEPS: usize = 8;

/// Which workspaces a window shows itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Holds {
    /// The main window: all but those in windows of their own.
    AllBut(HashSet<WorkspaceId>),
    /// A window of its own: this one.
    Only(WorkspaceId),
}

impl Default for Holds {
    fn default() -> Self {
        Self::AllBut(HashSet::new())
    }
}

impl Holds {
    /// Whether this window is the one that shows `workspace`.
    pub fn here(&self, workspace: &WorkspaceId) -> bool {
        match self {
            Self::AllBut(taken) => !taken.contains(workspace),
            Self::Only(own) => own == workspace,
        }
    }

    /// Say that `workspace` was taken out of the main window, or came back.
    pub fn set_taken(&mut self, workspace: &WorkspaceId, out: bool) {
        if let Self::AllBut(taken) = self {
            match out {
                true => taken.insert(workspace.clone()),
                false => taken.remove(workspace),
            };
        }
    }
}

/// Where the next window of its own goes, with `open` of them there already:
/// over `main`, a step further down and across each time.
pub fn place(main: Bounds<Pixels>, open: usize) -> Bounds<Pixels> {
    let step = px(STEP * (open % STEPS + 1) as f32);
    Bounds::new(main.origin + point(step, step), SIZE)
}

/// The palette's line that takes the workspace on screen out of the main
/// window, or back into it.
pub fn entry(own_window: bool) -> Entry {
    let key = match own_window {
        true => "palette.popout.back",
        false => "palette.popout.open",
    };
    Entry {
        id: "window:popout".into(),
        label: rust_i18n::t!(key).to_string(),
        hint: None,
        command: Command::PopOut,
    }
}

/// Whether a window without a sidebar can do `command`. What is typed into the
/// sidebar or steps through its list is the main window's.
pub fn offers(command: &Command) -> bool {
    !matches!(
        command,
        Command::TogglePanel(Panel::Sidebar)
            | Command::NextSession
            | Command::PreviousSession
            | Command::CloseAllTabs
            | Command::NavigateBack
            | Command::NavigateForward
            | Command::Project(_)
            | Command::Row(
                RowAction::Rename | RowAction::Move | RowAction::Folder | RowAction::StatusNote
            )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> WorkspaceId {
        WorkspaceId(name.into())
    }

    #[test]
    fn a_workspace_is_shown_by_one_window() {
        let (a, b) = (id("repo/a"), id("repo/b"));
        let mut main = Holds::default();
        assert!(main.here(&a) && main.here(&b));
        main.set_taken(&a, true);
        let mut own = Holds::Only(a.clone());
        for workspace in [&a, &b] {
            assert_ne!(main.here(workspace), own.here(workspace));
        }
        own.set_taken(&a, true);
        assert!(own.here(&a), "a window of its own gives nothing away");
        main.set_taken(&a, false);
        assert_eq!(main, Holds::default());
    }

    #[test]
    fn windows_do_not_cover_each_other_or_walk_off_the_screen() {
        let main = Bounds::new(point(px(100.), px(50.)), size(px(1440.), px(920.)));
        let places: Vec<_> = (0..STEPS).map(|open| place(main, open).origin).collect();
        for (index, origin) in places.iter().enumerate() {
            assert!(!places[..index].contains(origin));
            assert_ne!(*origin, main.origin);
        }
        assert_eq!(place(main, STEPS).origin, places[0]);
    }

    #[test]
    fn a_window_of_its_own_offers_nothing_it_cannot_show() {
        assert!(!offers(&Command::TogglePanel(Panel::Sidebar)));
        assert!(offers(&Command::TogglePanel(Panel::RightPanel)));
        assert!(!offers(&Command::Row(RowAction::Rename)));
        assert!(offers(&Command::Row(RowAction::TogglePin)));
        assert!(offers(&entry(true).command));
        assert_ne!(entry(true).label, entry(false).label);
    }
}
