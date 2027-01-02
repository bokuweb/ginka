//! Which panels are open, and how big they are.
//!
//! Modelled on VS Code: each panel toggles independently, a closed panel
//! remembers the size it had, and the state survives a restart. The centre
//! column is not a panel — it can never be closed, so there is no arrangement
//! that leaves the window empty.

use ginka_core::settings::{AppSettings, WorkspaceLayoutSettings};
use ginka_protocol::WorkspaceId;
use gpui::{Pixels, Point, px};

/// How tall the strip across the top of each column is.
///
/// There is no window-wide title bar (`docs/ui.md` §3.1): each column paints
/// itself to the top of the window and carries its own controls, which is what
/// makes the window read as one surface rather than as a bar over a layout.
/// The three strips share this height so their contents sit on one line.
pub const HEADER_HEIGHT: Pixels = px(44.);

/// Window coordinates cover the entire header even when a pane is empty.
#[derive(Default)]
pub struct HeaderDrag(Option<Point<Pixels>>);

impl HeaderDrag {
    /// Remember a primary press only if it starts inside the header.
    pub fn press(&mut self, position: Point<Pixels>) {
        self.0 = (px(0.)..HEADER_HEIGHT)
            .contains(&position.y)
            .then_some(position);
    }

    /// Begin moving once, unless the button was released or another drag took over.
    pub fn moved(&mut self, position: Point<Pixels>, held: bool) -> bool {
        if !held {
            self.0 = None;
        }
        if let Some(start) = self.0
            && (position - start).magnitude() >= 3.0
        {
            self.0 = None;
            return true;
        }
        false
    }

    /// Return whether this was a click eligible for the system double-click action.
    pub fn release(&mut self, position: Point<Pixels>) -> bool {
        self.0
            .take()
            .is_some_and(|start| (position - start).magnitude() < 3.0)
    }
}

/// What macOS reserves at the leading edge for the traffic lights; elsewhere
/// the window's buttons are not ours to make room for, and this is a margin.
///
/// Whichever column is leftmost has to leave this much room before its own
/// controls start, so it moves from the sidebar to the centre column when the
/// sidebar is closed.
pub const TRAFFIC_LIGHT_INSET: Pixels = if cfg!(target_os = "macos") {
    px(78.)
} else {
    HEADER_MARGIN
};

/// The leading margin of a header with no traffic lights over it.
const HEADER_MARGIN: Pixels = px(10.);

/// How far the leading column's header starts from the window's edge.
///
/// A full-screen window has no traffic lights (macOS hides them with the menu
/// bar), so room kept for them there is a hole beside the controls.
pub const fn leading_inset(fullscreen: bool) -> Pixels {
    if fullscreen {
        HEADER_MARGIN
    } else {
        TRAFFIC_LIGHT_INSET
    }
}

/// The narrowest and widest the sidebar can be dragged: a row's title beside
/// its age at one end, and short of the old two-column navigator at the other.
pub const SIDEBAR_RANGE: std::ops::Range<Pixels> = px(240.)..px(400.);

/// The narrowest and widest the right panel can be dragged.
pub const RIGHT_PANEL_RANGE: std::ops::Range<Pixels> = px(280.)..px(720.);

/// How narrow the centre column may get before the panels beside it give way.
///
/// With both panels at their narrowest this is exactly what the smallest
/// window leaves: any wider and the right panel runs off the window's edge.
pub const CENTRE_MIN_WIDTH: Pixels = px(360.);

/// The narrowest the window can be made.
pub const WINDOW_MIN_WIDTH: Pixels = px(880.);

/// The narrowest width the two-column navigator could be saved at. A saved
/// width from here up describes that layout, not a single column.
const TWO_COLUMN_WIDTH: f32 = 420.;

/// Width of a place's own list column — the Inbox's items, the Notes list —
/// and of any fixed pane a place opens beside its content.
///
/// One value so moving between places does not shift the content edge.
pub const PLACE_PANE_WIDTH: Pixels = px(360.);

/// The panels the user can open and close.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Panel {
    /// The session list on the left.
    Sidebar,
    /// The surfaces column on the right.
    RightPanel,
    /// The terminal dock under the composer.
    TerminalDock,
}

impl Panel {
    /// Every panel, in the order the View menu and palette list them.
    pub const ALL: &'static [Panel] = &[Panel::Sidebar, Panel::RightPanel, Panel::TerminalDock];

    /// The panel's stable English name, used as an element id; what the reader
    /// sees is [`Panel::title`].
    pub fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::RightPanel => "Right Panel",
            Self::TerminalDock => "Terminal",
        }
    }

    /// The panel's name in the command palette, in the window's language.
    pub fn title(self) -> String {
        match self {
            Self::Sidebar => rust_i18n::t!("panel.name.sidebar"),
            Self::RightPanel => rust_i18n::t!("panel.name.right"),
            Self::TerminalDock => rust_i18n::t!("panel.name.terminal"),
        }
        .to_string()
    }
}

/// Open state and remembered size of each panel; sizes are logical pixels and survive closing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    sidebar_open: bool,
    right_open: bool,
    dock_open: bool,
    sidebar_width: f32,
    right_width: f32,
    dock_height: f32,
}

impl Layout {
    /// Restore the global arrangement, replacing a width saved for the two-column navigator (420 px and up) with the default.
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            sidebar_open: settings.sidebar_open,
            right_open: settings.right_panel_open,
            dock_open: settings.terminal_dock_open,
            // The two-column navigator started where this one's range ends,
            // so a width it saved would open as wide as the sidebar goes.
            sidebar_width: if settings.sidebar_width >= TWO_COLUMN_WIDTH {
                AppSettings::default().sidebar_width
            } else {
                settings.sidebar_width
            },
            right_width: settings.right_panel_width,
            dock_height: settings.terminal_dock_height,
        }
    }

    /// Restore global navigation plus the arrangement saved for `workspace`.
    pub fn for_workspace(settings: &AppSettings, workspace: Option<&WorkspaceId>) -> Self {
        let mut layout = Self::from_settings(settings);
        let Some(saved) =
            workspace.and_then(|workspace| settings.workspace_layouts.get(&workspace.0))
        else {
            return layout;
        };
        layout.right_open = saved.right_panel_open;
        layout.right_width = saved.right_panel_width;
        layout.dock_open = saved.terminal_dock_open;
        layout.dock_height = saved.terminal_dock_height;
        layout
    }

    /// Write the layout back over a settings value, leaving its other fields
    /// (the appearance, the locale) untouched.
    pub fn write_into(&self, settings: &mut AppSettings) {
        settings.sidebar_open = self.sidebar_open;
        settings.right_panel_open = self.right_open;
        settings.terminal_dock_open = self.dock_open;
        settings.sidebar_width = self.sidebar_width;
        settings.right_panel_width = self.right_width;
        settings.terminal_dock_height = self.dock_height;
    }

    /// Save workspace-owned panels while leaving global navigation untouched.
    pub fn write_workspace_into(&self, workspace: &WorkspaceId, settings: &mut AppSettings) {
        let active_surface = settings
            .workspace_layouts
            .get(&workspace.0)
            .and_then(|saved| saved.active_surface.clone());
        let terminal_split = settings
            .workspace_layouts
            .get(&workspace.0)
            .and_then(|saved| saved.terminal_split.clone());
        let terminal_active = settings
            .workspace_layouts
            .get(&workspace.0)
            .and_then(|saved| saved.terminal_active.clone());
        let surface_dock = settings
            .workspace_layouts
            .get(&workspace.0)
            .and_then(|saved| saved.surface_dock.clone());
        settings.workspace_layouts.insert(
            workspace.0.clone(),
            WorkspaceLayoutSettings {
                right_panel_open: self.right_open,
                right_panel_width: self.right_width,
                terminal_dock_open: self.dock_open,
                terminal_dock_height: self.dock_height,
                active_surface,
                terminal_split,
                terminal_active,
                surface_dock,
            },
        );
        settings.sidebar_open = self.sidebar_open;
        settings.sidebar_width = self.sidebar_width;
    }

    /// Whether `panel` is currently shown.
    pub fn is_open(&self, panel: Panel) -> bool {
        match panel {
            Panel::Sidebar => self.sidebar_open,
            Panel::RightPanel => self.right_open,
            Panel::TerminalDock => self.dock_open,
        }
    }

    /// Returns true when the state actually changed, so callers can skip a
    /// redraw and a settings write that would be a no-op.
    pub fn toggle(&mut self, panel: Panel) -> bool {
        let open = !self.is_open(panel);
        self.set_open(panel, open);
        true
    }

    /// What leaves the conversation alone in the window, or undoes that: the
    /// panels to remember as put away, and those to open or close now.
    ///
    /// With nothing put away and nothing open there is one thing to do, which
    /// is to bring the sidebar back.
    pub fn alone(&self, put_away: &[Panel]) -> (Vec<Panel>, Vec<Panel>) {
        let open: Vec<Panel> = Panel::ALL
            .iter()
            .copied()
            .filter(|panel| self.is_open(*panel))
            .collect();
        match (open.is_empty(), put_away.is_empty()) {
            (false, _) => (open.clone(), open),
            (true, false) => (Vec::new(), put_away.to_vec()),
            (true, true) => (Vec::new(), vec![Panel::Sidebar]),
        }
    }

    /// Show or hide `panel`, keeping its size for when it reopens.
    pub fn set_open(&mut self, panel: Panel, open: bool) {
        match panel {
            Panel::Sidebar => self.sidebar_open = open,
            Panel::RightPanel => self.right_open = open,
            Panel::TerminalDock => self.dock_open = open,
        }
    }

    /// Record a drag-resize. The size is kept even while the panel is closed,
    /// so reopening restores what the user had rather than a default.
    pub fn set_size(&mut self, panel: Panel, size: Pixels) {
        let value = f32::from(size);
        match panel {
            Panel::Sidebar => self.sidebar_width = value,
            Panel::RightPanel => self.right_width = value,
            Panel::TerminalDock => self.dock_height = value,
        }
    }

    /// What occupies each slot of the horizontal group, in render order.
    ///
    /// `None` is the centre column, which has no stored size. Closing a panel
    /// shifts every slot after it, so the resize callback must consult this
    /// rather than assume index 0 is the sidebar.
    pub fn columns(&self) -> Vec<Option<Panel>> {
        let mut slots = Vec::with_capacity(3);
        if self.sidebar_open {
            slots.push(Some(Panel::Sidebar));
        }
        slots.push(None);
        if self.right_open {
            slots.push(Some(Panel::RightPanel));
        }
        slots
    }

    /// The same, for the centre column's vertical split.
    pub fn rows(&self) -> Vec<Option<Panel>> {
        let mut slots = vec![None];
        if self.dock_open {
            slots.push(Some(Panel::TerminalDock));
        }
        slots
    }

    /// Record the sizes a drag produced, ignoring the centre column.
    ///
    /// Extra sizes are ignored rather than trusted: a mismatch means the
    /// toolkit's state and our slot map disagree, and guessing would write one
    /// panel's size over another's.
    pub fn record_sizes(&mut self, slots: &[Option<Panel>], sizes: &[Pixels]) {
        for (slot, size) in slots.iter().zip(sizes) {
            if let Some(panel) = slot {
                self.set_size(*panel, *size);
            }
        }
    }

    /// How wide the sidebar and the right panel are drawn in a window `width`
    /// wide, either being zero while it is closed.
    ///
    /// Each keeps the width the reader left it at whatever the window does;
    /// only when the conversation would fall under [`CENTRE_MIN_WIDTH`] do
    /// they give way, the right panel first.
    pub fn side_widths(&self, width: Pixels, sidebar: bool, right: bool) -> (Pixels, Pixels) {
        let wanted = |open: bool, panel: Panel| match open {
            true => self.size(panel),
            false => px(0.),
        };
        let sidebar_wanted = wanted(sidebar, Panel::Sidebar);
        let mut right_width = wanted(right, Panel::RightPanel);
        let spare = width - CENTRE_MIN_WIDTH;
        if right {
            right_width = right_width
                .min(spare - sidebar_wanted)
                .max(RIGHT_PANEL_RANGE.start);
        }
        let sidebar_width = match sidebar {
            true => sidebar_wanted
                .min(spare - right_width)
                .max(SIDEBAR_RANGE.start),
            false => px(0.),
        };
        (sidebar_width, right_width)
    }

    /// The panel's remembered width (or, for the dock, height), open or not.
    pub fn size(&self, panel: Panel) -> Pixels {
        px(match panel {
            Panel::Sidebar => self.sidebar_width,
            Panel::RightPanel => self.right_width,
            Panel::TerminalDock => self.dock_height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_core::settings::SurfaceArrangement;

    #[test]
    fn the_conversation_is_left_alone_and_gets_its_panels_back() {
        let mut layout = Layout::from_settings(&AppSettings::default());
        layout.set_open(Panel::TerminalDock, true);
        let (away, turned) = layout.alone(&[]);
        assert_eq!(turned, [Panel::Sidebar, Panel::TerminalDock]);
        for panel in turned {
            layout.toggle(panel);
        }
        let (rest, back) = layout.alone(&away);
        assert_eq!((rest, back), (Vec::new(), away));
        assert_eq!(layout.alone(&[]).1, [Panel::Sidebar]);
    }

    #[test]
    fn drag_can_start_anywhere_across_the_header_and_only_once() {
        let mut drag = HeaderDrag::default();
        for x in [90., 310., 1100.] {
            let at = |y| gpui::point(px(x), px(y));
            drag.press(at(43.));
            assert!(!drag.moved(at(44.), true));
            assert!(drag.moved(at(49.), true));
            assert!(!drag.moved(at(55.), true));
            assert!(!drag.release(at(43.)));
            drag.press(at(44.));
            assert!(!drag.moved(at(20.), true));
            drag.press(at(12.));
            assert!(drag.release(at(13.)));
            assert!(!drag.moved(at(24.), true));
            drag.press(at(12.));
            assert!(!drag.moved(at(22.), false));
            assert!(!drag.moved(at(24.), true));
        }
    }

    /// Settings with every panel open.
    ///
    /// The defaults start the right panel and the dock closed — they have
    /// nothing in them until M3 — but these tests are about how the
    /// arrangement behaves, not about what it starts as.
    fn all_open() -> AppSettings {
        AppSettings {
            sidebar_open: true,
            right_panel_open: true,
            terminal_dock_open: true,
            ..AppSettings::default()
        }
    }

    #[test]
    fn a_full_screen_header_keeps_no_room_for_absent_traffic_lights() {
        assert_eq!(leading_inset(false), TRAFFIC_LIGHT_INSET);
        assert_eq!(leading_inset(true), HEADER_MARGIN);
    }

    #[test]
    fn round_trips_through_settings() {
        let mut settings = all_open();
        let mut layout = Layout::from_settings(&settings);
        layout.toggle(Panel::RightPanel);
        layout.toggle(Panel::TerminalDock);
        layout.write_into(&mut settings);

        let restored = Layout::from_settings(&settings);
        assert_eq!(restored, layout);
        assert!(!restored.is_open(Panel::RightPanel));
        assert!(restored.is_open(Panel::Sidebar));
    }

    #[test]
    fn a_closed_panel_keeps_its_size() {
        let mut layout = Layout::from_settings(&AppSettings::default());
        layout.set_size(Panel::Sidebar, px(320.));
        layout.toggle(Panel::Sidebar);
        assert!(!layout.is_open(Panel::Sidebar));
        // Reopening must restore the user's width, not the default.
        layout.toggle(Panel::Sidebar);
        assert_eq!(layout.size(Panel::Sidebar), px(320.));
    }

    #[test]
    fn a_width_saved_for_two_columns_returns_to_the_default() {
        for (saved, restored) in [(520., 288.), (420., 288.), (310., 310.)] {
            let settings = AppSettings {
                sidebar_width: saved,
                ..AppSettings::default()
            };
            let layout = Layout::from_settings(&settings);
            assert_eq!(layout.size(Panel::Sidebar), px(restored));
        }
        assert!(SIDEBAR_RANGE.contains(&px(AppSettings::default().sidebar_width)));
        assert!(SIDEBAR_RANGE.end < px(TWO_COLUMN_WIDTH));
    }

    #[test]
    fn every_column_fits_the_narrowest_window() {
        let narrowest = SIDEBAR_RANGE.start + CENTRE_MIN_WIDTH + RIGHT_PANEL_RANGE.start;
        assert!(narrowest <= WINDOW_MIN_WIDTH);
    }

    #[test]
    fn closing_every_panel_is_allowed() {
        // The centre column is not a panel, so there is no empty-window state
        // to guard against -- unlike VS Code, we have nothing to fall back to.
        let mut layout = Layout::from_settings(&AppSettings::default());
        for panel in Panel::ALL {
            layout.set_open(*panel, false);
        }
        assert!(Panel::ALL.iter().all(|panel| !layout.is_open(*panel)));
    }

    #[test]
    fn slots_track_which_panels_are_open() {
        let mut layout = Layout::from_settings(&all_open());
        assert_eq!(
            layout.columns(),
            vec![Some(Panel::Sidebar), None, Some(Panel::RightPanel)]
        );

        layout.set_open(Panel::Sidebar, false);
        // The centre column has moved to index 0.
        assert_eq!(layout.columns(), vec![None, Some(Panel::RightPanel)]);
    }

    #[test]
    fn a_resize_with_the_sidebar_closed_does_not_write_the_centre_width_into_it() {
        let mut layout = Layout::from_settings(&all_open());
        let original = layout.size(Panel::Sidebar);
        layout.set_open(Panel::Sidebar, false);

        // Index 0 is now the centre column, index 1 the right panel.
        layout.record_sizes(&layout.columns(), &[px(900.), px(500.)]);

        assert_eq!(layout.size(Panel::Sidebar), original);
        assert_eq!(layout.size(Panel::RightPanel), px(500.));
    }

    #[test]
    fn record_sizes_ignores_a_length_mismatch_rather_than_guessing() {
        let mut layout = Layout::from_settings(&all_open());
        let slots = layout.columns();
        // One size short: the right panel keeps whatever it had.
        let right = layout.size(Panel::RightPanel);
        layout.record_sizes(&slots, &[px(300.), px(900.)]);
        assert_eq!(layout.size(Panel::Sidebar), px(300.));
        assert_eq!(layout.size(Panel::RightPanel), right);
    }

    #[test]
    fn the_side_panels_keep_their_width_until_the_conversation_needs_it() {
        let mut layout = Layout::from_settings(&all_open());
        layout.set_size(Panel::Sidebar, px(300.));
        layout.set_size(Panel::RightPanel, px(500.));
        for width in [1160., 1500., 2560.] {
            assert_eq!(
                layout.side_widths(px(width), true, true),
                (px(300.), px(500.))
            );
        }
        // The right panel gives way first, then the sidebar, each to its own
        // least width.
        assert_eq!(
            layout.side_widths(px(1000.), true, true),
            (px(300.), px(340.))
        );
        assert_eq!(
            layout.side_widths(px(900.), true, true),
            (px(260.), px(280.))
        );
        assert_eq!(
            layout.side_widths(px(600.), true, true),
            (px(240.), px(280.))
        );
        assert_eq!(
            layout.side_widths(px(1500.), true, false),
            (px(300.), px(0.))
        );
    }

    #[test]
    fn rows_carry_the_dock_only_when_it_is_open() {
        let mut layout = Layout::from_settings(&all_open());
        assert_eq!(layout.rows(), vec![None, Some(Panel::TerminalDock)]);
        layout.set_open(Panel::TerminalDock, false);
        assert_eq!(layout.rows(), vec![None]);
    }

    #[test]
    fn the_arrangement_survives_a_restart() {
        // The one path that cannot be exercised by clicking: toggle, write to
        // disk, and read it back the way the next launch will.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.json");

        let mut settings = all_open();
        let mut layout = Layout::from_settings(&settings);
        layout.toggle(Panel::RightPanel);
        layout.set_size(Panel::Sidebar, px(352.));
        layout.set_size(Panel::TerminalDock, px(180.));
        layout.write_into(&mut settings);
        ginka_core::settings::save(&path, &settings).unwrap();

        let reloaded: AppSettings = ginka_core::settings::load(&path);
        let restored = Layout::from_settings(&reloaded);
        assert_eq!(restored, layout);
        assert!(!restored.is_open(Panel::RightPanel));
        assert_eq!(restored.size(Panel::Sidebar), px(352.));
        assert_eq!(restored.size(Panel::TerminalDock), px(180.));
    }

    #[test]
    fn workspace_arrangements_override_surfaces_but_share_navigation() {
        let mut settings = all_open();
        settings.workspace_layouts.insert(
            "comet/main".into(),
            WorkspaceLayoutSettings {
                right_panel_open: false,
                right_panel_width: 560.0,
                terminal_dock_open: true,
                terminal_dock_height: 180.0,
                active_surface: Some("files".into()),
                terminal_split: None,
                terminal_active: None,
                surface_dock: None,
            },
        );
        let workspace = WorkspaceId("comet/main".into());
        let layout = Layout::for_workspace(&settings, Some(&workspace));

        assert!(layout.is_open(Panel::Sidebar));
        assert!(!layout.is_open(Panel::RightPanel));
        assert!(layout.is_open(Panel::TerminalDock));
        assert_eq!(layout.size(Panel::RightPanel), px(560.0));
        assert_eq!(layout.size(Panel::TerminalDock), px(180.0));
    }

    #[test]
    fn saving_one_workspace_preserves_its_surface_and_other_arrangements() {
        let mut settings = all_open();
        settings.workspace_layouts.insert(
            "comet/main".into(),
            WorkspaceLayoutSettings {
                active_surface: Some("files".into()),
                terminal_split: Some(["left".into(), "right".into()]),
                terminal_active: Some("right".into()),
                surface_dock: Some(SurfaceArrangement::Tabs {
                    surfaces: vec!["files".into(), "git".into()],
                    active: 0,
                }),
                ..WorkspaceLayoutSettings::default()
            },
        );
        let other = WorkspaceLayoutSettings {
            right_panel_open: true,
            right_panel_width: 640.0,
            terminal_dock_open: true,
            terminal_dock_height: 300.0,
            active_surface: Some("git".into()),
            terminal_split: None,
            terminal_active: None,
            surface_dock: None,
        };
        settings
            .workspace_layouts
            .insert("comet/review".into(), other.clone());

        let workspace = WorkspaceId("comet/main".into());
        let mut layout = Layout::for_workspace(&settings, Some(&workspace));
        layout.set_open(Panel::RightPanel, true);
        layout.set_size(Panel::RightPanel, px(510.0));
        layout.write_workspace_into(&workspace, &mut settings);

        let saved = settings.workspace_layouts.get(&workspace.0).unwrap();
        assert_eq!(saved.active_surface.as_deref(), Some("files"));
        assert_eq!(saved.terminal_split, Some(["left".into(), "right".into()]));
        assert_eq!(saved.terminal_active.as_deref(), Some("right"));
        assert_eq!(
            saved.surface_dock,
            Some(SurfaceArrangement::Tabs {
                surfaces: vec!["files".into(), "git".into()],
                active: 0,
            })
        );
        assert_eq!(saved.right_panel_width, 510.0);
        assert_eq!(settings.workspace_layouts.get("comet/review"), Some(&other));
    }

    #[test]
    fn every_panel_is_labelled() {
        for panel in Panel::ALL {
            assert!(!panel.label().is_empty());
        }
    }
}
