//! Design tokens.
//!
//! The single source of truth for colour, radius and motion is
//! `assets/themes/*.json`, which implements `docs/ui.md` §2. Views resolve
//! everything through the `Tokens` global — no view hardcodes a colour, a
//! radius or a duration (`AGENTS.md` rule 9), because that is what makes a new
//! theme a data change instead of a refactor.

use ginka_core::settings::Appearance;
use gpui::{
    App, Background, BoxShadow, Global, Hsla, Rgba, WindowAppearance, linear_color_stop,
    linear_gradient, px,
};
use gpui_component::highlighter::HighlightTheme;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

const DARK: &str = include_str!("../../../assets/themes/dark.json");
const LIGHT: &str = include_str!("../../../assets/themes/light.json");

/// Which of the two built-in palettes is on screen, after `Appearance::System` has been resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The light palette, `assets/themes/light.json`.
    Light,
    /// The dark glass palette, `assets/themes/dark.json`.
    Dark,
}

impl Mode {
    /// Resolve the user's choice against the window's actual appearance.
    ///
    /// `Appearance::System` is not a third theme: it is a deferral to the OS,
    /// and the OS answer can change while the app is running (see
    /// `Window::observe_window_appearance`).
    pub fn resolve(choice: Appearance, system: WindowAppearance) -> Self {
        match choice {
            Appearance::Light => Self::Light,
            Appearance::Dark => Self::Dark,
            Appearance::System => match system {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
                WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
            },
        }
    }
}

/// The choice the dark-mode toggle makes: the opposite of what is on screen,
/// made explicit, so one press always visibly switches — even from System.
pub fn toggled(current: Appearance, system: WindowAppearance) -> Appearance {
    match Mode::resolve(current, system) {
        Mode::Dark => Appearance::Light,
        Mode::Light => Appearance::Dark,
    }
}

/// The complete token set.
///
/// Fields are deliberately exhaustive rather than added on demand: the palette
/// is a contract themes are authored against, and a token that appears only
/// when some view happens to need it cannot be validated in `assets/themes/`.
/// Consumers arrive as milestones land, so unused members are expected here and
/// only here.
#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct Tokens {
    /// Human-readable theme name from the theme file, e.g. "Ginka Dark".
    pub name: String,
    /// Whether the palette is authored for a light or a dark window.
    pub appearance: ThemeAppearance,
    /// Every colour the app may paint.
    pub colors: Colors,
    /// Corner radii, in pixels.
    pub radius: Radii,
    /// Motion durations, in milliseconds.
    pub duration_ms: Durations,
}

/// The `appearance` a theme file declares; decides which toolkit mode and derived tints apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeAppearance {
    /// Dark text on a light window.
    Light,
    /// Light text on the dark glass window; the default.
    #[default]
    Dark,
}

impl From<Mode> for ThemeAppearance {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Light => Self::Light,
            Mode::Dark => Self::Dark,
        }
    }
}

/// Everything a window is painted with.
#[derive(Debug, Clone)]
pub struct Theme {
    /// The tokens views resolve against.
    pub tokens: Tokens,
    /// The colours of code.
    pub syntax: Arc<HighlightTheme>,
}

impl Theme {
    /// The theme that comes with the app for `mode`.
    pub fn built_in(mode: Mode) -> Self {
        Self {
            tokens: Tokens::load(mode),
            syntax: match mode {
                Mode::Dark => HighlightTheme::default_dark(),
                Mode::Light => HighlightTheme::default_light(),
            },
        }
    }
}

/// Every colour the app may paint.
///
/// `deny_unknown_fields` plus non-optional members means a theme file that
/// misspells or omits a token fails to parse instead of rendering a black hole
/// somewhere in the UI.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Colors {
    #[serde(skip)]
    appearance: ThemeAppearance,
    /// Translucent window base the blur shows through; `bg.window`.
    #[serde(rename = "bg.window", deserialize_with = "hex")]
    pub bg_window: Hsla,
    /// Faint tint behind the project rail; `bg.sidebar`.
    #[serde(rename = "bg.sidebar", deserialize_with = "hex")]
    pub bg_sidebar: Hsla,
    /// Fill for cards, the composer and fields; `bg.surface`.
    #[serde(rename = "bg.surface", deserialize_with = "hex")]
    pub bg_surface: Hsla,
    /// Fill for raised surfaces and the selected sidebar row; `bg.raised`.
    #[serde(rename = "bg.raised", deserialize_with = "hex")]
    pub bg_raised: Hsla,
    /// Opaque background of the terminal pane; `bg.terminal`.
    #[serde(rename = "bg.terminal", deserialize_with = "hex")]
    pub bg_terminal: Hsla,
    /// Panel separators; `border.subtle`.
    #[serde(rename = "border.subtle", deserialize_with = "hex")]
    pub border_subtle: Hsla,
    /// Border of a focused input or selected row; `border.strong`.
    #[serde(rename = "border.strong", deserialize_with = "hex")]
    pub border_strong: Hsla,
    /// Titles and the reader's own messages; `text.primary`.
    #[serde(rename = "text.primary", deserialize_with = "hex")]
    pub text_primary: Hsla,
    /// Subtitles, metadata and transcript body; `text.secondary`.
    #[serde(rename = "text.secondary", deserialize_with = "hex")]
    pub text_secondary: Hsla,
    /// Timestamps and placeholders; `text.muted`.
    #[serde(rename = "text.muted", deserialize_with = "hex")]
    pub text_muted: Hsla,
    /// Links, focus, text selection and the unread mark: never a fill behind a row.
    #[serde(deserialize_with = "hex")]
    pub accent: Hsla,
    /// An agent that is running; `status.working`.
    #[serde(rename = "status.working", deserialize_with = "hex")]
    pub status_working: Hsla,
    /// An agent waiting on the user; `status.attention`.
    #[serde(rename = "status.attention", deserialize_with = "hex")]
    pub status_attention: Hsla,
    /// A completed agent or an open pull request; `status.done`.
    #[serde(rename = "status.done", deserialize_with = "hex")]
    pub status_done: Hsla,
    /// A failed agent or a closed pull request; `status.error`.
    #[serde(rename = "status.error", deserialize_with = "hex")]
    pub status_error: Hsla,
    /// Background tint behind inline code; `code.bg`.
    #[serde(rename = "code.bg", deserialize_with = "hex")]
    pub code_bg: Hsla,
}

/// Corner radii, in pixels: one per kind of object, and no others.
///
/// A corner follows from what a thing is, never from arithmetic on another
/// corner: that is how nested ones used to grow past the window's own. A test
/// reads the views and refuses anything else (`docs/ui.md` § Geometry).
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Radii {
    /// The window's own corners, which are the platform's.
    pub window: f32,
    /// What holds other things: a dialog, a menu, the composer, a tray, a
    /// message of the reader's.
    pub surface: f32,
    /// What is pressed, typed in or chosen, and what lies in a surface: a
    /// button, a field, a row, a tab, a chip, a card in a tray.
    pub control: f32,
    /// What sits inside a control: a count, a key, a status word, a segment,
    /// a tab's close.
    pub mark: f32,
}

/// Motion durations. `docs/ui.md` §1: ~260 ms for layout, ~120 ms for feedback.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Durations {
    /// Hover and press feedback (~120 ms).
    pub quick: u64,
    /// A panel coming in or going (~200 ms).
    pub fade: u64,
    /// Layout changes such as list reordering (~260 ms).
    pub standard: u64,
}

#[allow(dead_code)]
impl Durations {
    /// `quick` as a `Duration`.
    pub fn quick(&self) -> Duration {
        Duration::from_millis(self.quick)
    }

    /// `standard` as a `Duration`.
    pub fn standard(&self) -> Duration {
        Duration::from_millis(self.standard)
    }

    /// `fade` as a `Duration`.
    pub fn fade(&self) -> Duration {
        Duration::from_millis(self.fade)
    }
}

impl Tokens {
    /// Copy the active app palette into the shared component contract.
    ///
    /// The shared component follows Ginka's active light or dark palette.
    pub fn as_shared(&self) -> bgpui_kit::ThemeTokens {
        bgpui_kit::ThemeTokens {
            name: self.name.clone(),
            appearance: match self.appearance {
                ThemeAppearance::Light => "light",
                ThemeAppearance::Dark => "dark",
            }
            .to_owned(),
            colors: bgpui_kit::Colors {
                bg_window: self.colors.bg_window,
                bg_sidebar: self.colors.bg_sidebar,
                bg_surface: self.colors.bg_surface,
                bg_raised: self.colors.bg_raised,
                bg_terminal: self.colors.bg_terminal,
                border_subtle: self.colors.border_subtle,
                border_strong: self.colors.border_strong,
                text_primary: self.colors.text_primary,
                text_secondary: self.colors.text_secondary,
                text_muted: self.colors.text_muted,
                accent: self.colors.accent,
                status_working: self.colors.status_working,
                status_attention: self.colors.status_attention,
                status_done: self.colors.status_done,
                status_error: self.colors.status_error,
                code_bg: self.colors.code_bg,
            },
            radius: bgpui_kit::Radii {
                window: self.radius.window,
                card: self.radius.surface,
                panel: self.radius.surface,
                row: self.radius.control,
            },
            duration_ms: bgpui_kit::Durations {
                quick: self.duration_ms.quick,
                standard: self.duration_ms.standard,
                fade: Some(self.duration_ms.fade),
            },
        }
    }

    /// Parse the compiled-in theme for `mode`; panics only if a built-in theme file is malformed.
    pub fn load(mode: Mode) -> Self {
        let source = match mode {
            Mode::Dark => DARK,
            Mode::Light => LIGHT,
        };
        // The themes are compiled in, so a parse failure is a build-time
        // authoring mistake and the tests below catch it.
        let mut tokens: Self = serde_json::from_str(source).expect("built-in theme is valid");
        tokens.colors.appearance = tokens.appearance;
        tokens
    }

    /// These, named `name`, with `colors` in place of their own. A token there
    /// is none of, or that is no colour, is refused.
    pub(crate) fn with(
        mut self,
        name: String,
        colors: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        for (token, color) in colors {
            let color = parse_hex(color).map_err(|error| format!("{token}: {error}"))?;
            *self
                .colors
                .token(token)
                .ok_or_else(|| format!("there is no colour named `{token}`"))? = color;
        }
        self.name = name;
        Ok(self)
    }

    /// The tokens installed as the app global; panics before `install` has run.
    pub fn global(cx: &App) -> &Tokens {
        cx.global::<Tokens>()
    }

    /// Make these the app global every view resolves against.
    fn install(self, cx: &mut App) {
        cx.set_global(SidebarTokens(self.for_sidebar(cfg!(target_os = "macos"))));
        cx.set_global(self);
    }

    /// The sidebar needs darker labels over light glass on a dark desktop.
    pub fn sidebar(cx: &App) -> &Tokens {
        &cx.global::<SidebarTokens>().0
    }

    fn for_sidebar(&self, native: bool) -> Self {
        let mut rail = self.clone();
        if native && rail.colors.light() {
            let ink = rail.colors.text_primary.opacity(0.25);
            rail.colors.text_muted = rail.colors.text_muted.blend(ink);
            rail.colors.text_secondary = rail.colors.text_secondary.blend(ink);
        }
        rail
    }
}

impl Global for Tokens {}

struct SidebarTokens(Tokens);
impl Global for SidebarTokens {}

/// Parse `#RRGGBB` or `#RRGGBBAA`.
///
/// Alpha lives in the token rather than at the call site: the sidebar's
/// translucency is a property of the theme, and a view that re-applies opacity
/// on top of it drifts out of spec.
fn hex<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Hsla, D::Error> {
    use serde::de::Error as _;
    let raw = String::deserialize(deserializer)?;
    parse_hex(&raw).map_err(D::Error::custom)
}

pub(crate) fn parse_hex(raw: &str) -> Result<Hsla, String> {
    let digits = raw.strip_prefix('#').unwrap_or(raw);
    if !digits.is_ascii() {
        return Err(format!("expected #RRGGBB or #RRGGBBAA, got {raw:?}"));
    }
    let (rgb, alpha) = match digits.len() {
        6 => (digits, 0xFF),
        8 => (
            &digits[..6],
            u8::from_str_radix(&digits[6..], 16).map_err(|e| e.to_string())?,
        ),
        other => {
            return Err(format!(
                "expected #RRGGBB or #RRGGBBAA, got {other} digits in {raw:?}"
            ));
        }
    };
    let value = u32::from_str_radix(rgb, 16).map_err(|e| e.to_string())?;
    Ok(Rgba {
        r: ((value >> 16) & 0xFF) as f32 / 255.0,
        g: ((value >> 8) & 0xFF) as f32 / 255.0,
        b: (value & 0xFF) as f32 / 255.0,
        a: alpha as f32 / 255.0,
    }
    .into())
}

/// Push our tokens into `gpui-component`'s theme.
///
/// The toolkit's components resolve their own palette through `cx.theme()`, so
/// a button drawn by the library and a row drawn by us have to agree. Mapping
/// once here is what keeps them from drifting; nothing else in the app should
/// touch `Theme::global_mut`.
pub fn apply(mode: Mode, cx: &mut App) {
    apply_theme(Theme::built_in(mode), cx);
}

/// [`apply`] for a theme that may be the reader's own.
pub fn apply_theme(applied: Theme, cx: &mut App) {
    applied.tokens.install(cx);
    let tokens = *Tokens::global(cx).colors();
    let radii = Tokens::global(cx).radius;

    let theme = gpui_component::Theme::global_mut(cx);
    theme.mode = if tokens.light() {
        gpui_component::ThemeMode::Light
    } else {
        gpui_component::ThemeMode::Dark
    };

    theme.colors.background = tokens.window_tint(cfg!(target_os = "macos"));
    theme.colors.foreground = tokens.text_primary;
    theme.colors.muted = tokens.bg_surface;
    // Placeholders and the like: a shade off what has been typed, or a
    // suggestion reads as an answer.
    theme.colors.muted_foreground = tokens.text_muted;
    theme.colors.border = tokens.border_subtle;
    theme.colors.accent = tokens.row_active();
    theme.colors.accent_foreground = tokens.text_primary;
    // A field paints the same surface a card does, so an input inside one
    // disappears into it and the card's own border is what carries focus. The
    // ring is the accent at a fraction of itself: a hard outline around the
    // composer reads as an error state, not as focus.
    theme.colors.input = tokens.bg_surface;
    theme.colors.ring = tokens.accent.opacity(0.45);
    theme.colors.selection = tokens.accent.opacity(0.32);
    theme.colors.caret = tokens.accent;
    // Unset, a link is the stock light theme's near-black, which is unreadable
    // on the dark surface.
    theme.colors.link = tokens.accent;
    theme.colors.link_hover = tokens.accent;
    theme.colors.link_active = tokens.accent;

    theme.colors.secondary = tokens.bg_surface;
    // Ghost buttons — the Git and terminal toolbars, the file tabs — read in
    // the secondary colour, like the sidebar's rows: they are controls around
    // the content, not the content.
    theme.colors.secondary_foreground = tokens.text_secondary;
    theme.colors.secondary_hover = tokens.surface_hover();
    theme.colors.secondary_active = tokens.surface_hover();

    theme.colors.scrollbar = tokens.transparent_surface();
    theme.colors.scrollbar_thumb = tokens.row_active();
    theme.colors.scrollbar_thumb_hover = tokens.surface_hover();

    theme.colors.sidebar = tokens.bg_sidebar;
    theme.colors.sidebar_foreground = tokens.text_primary;
    theme.colors.sidebar_border = tokens.border_subtle;
    theme.colors.sidebar_accent = tokens.row_active();
    theme.colors.sidebar_accent_foreground = tokens.text_primary;

    // Transparent, not `bg_window`. `Root` already paints the window's
    // translucent background; a second layer of the same colour composites with
    // it -- two coats of 82% is 97% -- and the glass turns opaque. Everything
    // stacked on top of `Root` must either be opaque by design (a card) or
    // paint nothing at all.
    theme.colors.title_bar = gpui::transparent_black();
    theme.colors.title_bar_border = tokens.border_subtle;
    theme.colors.window_border = tokens.border_subtle;

    theme.colors.popover = tokens.popover();
    theme.colors.popover_foreground = tokens.text_primary;
    theme.colors.list = tokens.transparent_surface();
    theme.colors.list_hover = tokens.row_hover();
    theme.colors.list_active = tokens.row_active();
    theme.colors.list_active_border = tokens.accent;
    // A placeholder bar (e1's loading skeletons): fainter than a hovered row,
    // so the ghost of a list never reads heavier than the list itself. Left
    // unset it falls back to the stock theme's opaque `secondary`.
    theme.colors.skeleton = tokens.text_primary.opacity(0.04);

    // A markdown table is ruled, not filled: its rows are told apart by space
    // and a hairline. Left unset these keep the toolkit's stock light values,
    // which in the dark theme paint a near-white band across an answer.
    theme.colors.table = tokens.transparent_surface();
    theme.colors.table_head = tokens.transparent_surface();
    theme.colors.table_head_foreground = tokens.text_primary;
    theme.colors.table_even = tokens.transparent_surface();
    theme.colors.table_hover = tokens.row_hover();
    theme.colors.table_active = tokens.row_active();
    theme.colors.table_active_border = tokens.accent;
    theme.colors.table_row_border = tokens.border_subtle;

    // Buttons, for the same reason: unset, a plain button is the stock light
    // theme's white slab. A plain button is a raised surface like a chip, and
    // a primary one is the light fill our own primary actions use.
    theme.colors.button = tokens.lifted();
    theme.colors.button_foreground = tokens.text_primary;
    theme.colors.button_hover = tokens.surface_hover();
    theme.colors.button_active = tokens.row_active();
    theme.colors.button_primary = tokens.primary_fill();
    theme.colors.button_primary_foreground = tokens.bg_window_opaque();
    theme.colors.button_primary_hover = tokens.primary_hover();
    theme.colors.button_primary_active = tokens.text_primary.opacity(0.8);
    theme.colors.button_secondary = tokens.bg_surface;
    theme.colors.button_secondary_foreground = tokens.text_primary;
    theme.colors.button_secondary_hover = tokens.surface_hover();
    theme.colors.button_secondary_active = tokens.row_active();

    theme.colors.tab_bar = tokens.transparent_surface();
    theme.colors.tab = tokens.transparent_surface();
    // Clear: a dock tab draws the shared tab shape inside itself
    // (`chrome::tab`), and a filled square around it would be a second tab.
    theme.colors.tab_active = tokens.transparent_surface();
    theme.colors.tab_foreground = tokens.text_secondary;
    theme.colors.tab_active_foreground = tokens.text_primary;

    theme.colors.primary = tokens.accent;
    theme.colors.primary_foreground = tokens.bg_window_opaque();
    theme.colors.primary_hover = tokens.accent.opacity(0.85);
    theme.colors.primary_active = tokens.accent.opacity(0.7);
    theme.colors.danger = tokens.status_error;
    theme.colors.success = tokens.status_done;

    // A toolkit button or field is a chip-sized object and takes a row's
    // corner, so it matches the chips and hand-drawn buttons beside it.
    // `docs/ui.md` § Geometry.
    theme.radius = gpui::px(radii.control);
    theme.radius_lg = gpui::px(radii.surface);
    theme.font_size = gpui::px(13.);
    theme.mono_font_size = gpui::px(12.);
    theme.highlight_theme = applied.syntax;

    // `Root` and several components paint from the derived semantic tokens
    // rather than from `colors`. Without regenerating them the window keeps the
    // toolkit's opaque default background, which cancels the glass surface.
    theme.tokens = (&theme.colors).into();
    theme.tokens.button_primary.background = tokens.primary_gradient();

    // The Base layer mirrors radius/colour for scrollbars and resize handles;
    // without this they keep the previous theme's values.
    gpui_component::Theme::sync_base(cx);
}

impl Tokens {
    /// The active palette.
    pub fn colors(&self) -> &Colors {
        &self.colors
    }
}

/// WCAG contrast between a text colour and the opaque fill under it.
pub fn contrast(text: Hsla, fill: Hsla) -> f32 {
    fn luminance(colour: Hsla) -> f32 {
        let rgb = Rgba::from(colour);
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
    }
    let (a, b) = (luminance(text), luminance(fill));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

impl Colors {
    /// Every colour, by its name in a theme file.
    pub fn named(&self) -> [(&'static str, Hsla); 16] {
        [
            ("bg.window", self.bg_window),
            ("bg.sidebar", self.bg_sidebar),
            ("bg.surface", self.bg_surface),
            ("bg.raised", self.bg_raised),
            ("bg.terminal", self.bg_terminal),
            ("border.subtle", self.border_subtle),
            ("border.strong", self.border_strong),
            ("text.primary", self.text_primary),
            ("text.secondary", self.text_secondary),
            ("text.muted", self.text_muted),
            ("accent", self.accent),
            ("status.working", self.status_working),
            ("status.attention", self.status_attention),
            ("status.done", self.status_done),
            ("status.error", self.status_error),
            ("code.bg", self.code_bg),
        ]
    }

    fn token(&mut self, name: &str) -> Option<&mut Hsla> {
        Some(match name {
            "bg.window" => &mut self.bg_window,
            "bg.sidebar" => &mut self.bg_sidebar,
            "bg.surface" => &mut self.bg_surface,
            "bg.raised" => &mut self.bg_raised,
            "bg.terminal" => &mut self.bg_terminal,
            "border.subtle" => &mut self.border_subtle,
            "border.strong" => &mut self.border_strong,
            "text.primary" => &mut self.text_primary,
            "text.secondary" => &mut self.text_secondary,
            "text.muted" => &mut self.text_muted,
            "accent" => &mut self.accent,
            "status.working" => &mut self.status_working,
            "status.attention" => &mut self.status_attention,
            "status.done" => &mut self.status_done,
            "status.error" => &mut self.status_error,
            "code.bg" => &mut self.code_bg,
            _ => return None,
        })
    }

    /// Every fill text may lie on, as it comes out on the opaque window.
    pub fn grounds(&self) -> [Hsla; 5] {
        let window = self.bg_window_opaque();
        let tray = window.blend(self.tray());
        [
            window,
            window.blend(self.bg_surface),
            window.blend(self.bg_raised),
            tray,
            tray.blend(self.lifted()),
        ]
    }

    /// Whether these are the light theme's colours.
    pub fn light(&self) -> bool {
        self.appearance == ThemeAppearance::Light
    }

    /// The recess cards sit in: a tint of the text colour, like a row's, so it
    /// tones what is behind it without adding a coat of its own.
    pub fn tray(&self) -> Hsla {
        self.text_primary
            .opacity(if self.light() { 0.026 } else { 0.035 })
    }

    /// The fill of what sits in a [`Self::tray`]: the lightest surface the
    /// theme has, so a card reads as nearer than what it lies in. Close to
    /// solid, because its own shadow lies under it and would grey it.
    pub fn lifted(&self) -> Hsla {
        let mut color = if self.light() {
            self.bg_surface
        } else {
            self.bg_raised
        };
        color.a = 0.94;
        color
    }

    /// The fill for a raised choice in a question.
    pub fn lit(&self) -> Hsla {
        if self.light() {
            self.lifted()
        } else {
            self.row_active()
        }
    }

    /// [`Self::lifted`] with nothing showing through, for tiles that overlap.
    pub fn tile(&self) -> Hsla {
        self.bg_window_opaque()
            .blend(self.tray())
            .blend(self.lifted())
    }

    /// The edge of something lifted: a hairline and the shadow it casts. Drawn
    /// as shadows, so putting one on does not change a control's size.
    pub fn lift_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow::new(px(0.), px(0.), self.border_subtle).spread_radius(px(1.)),
            self.cast(1., 2., 0., if self.light() { 0.045 } else { 0.3 }),
        ]
    }

    /// The shadow under a menu, a dialog or the palette: wide and pulled in
    /// at the sides, so it says "above" without drawing a second outline.
    pub fn float_shadow(&self) -> Vec<BoxShadow> {
        let (far, near) = if self.light() {
            (0.2, 0.07)
        } else {
            (0.6, 0.3)
        };
        vec![
            self.cast(18., 40., -12., far),
            self.cast(4., 12., -4., near),
        ]
    }

    fn cast(&self, down: f32, blur: f32, spread: f32, strength: f32) -> BoxShadow {
        BoxShadow::new(px(0.), px(down), gpui::black().opacity(strength))
            .blur_radius(px(blur))
            .spread_radius(px(spread))
    }

    /// The wash behind a status word, in the word's own colour.
    pub fn wash(&self, status: Hsla) -> Hsla {
        status.opacity(if self.light() { 0.1 } else { 0.16 })
    }

    /// The fill of a primary action: [`Self::primary_fill`], a shade lighter
    /// at its top edge, which is what makes it read as a key to press.
    pub fn primary_gradient(&self) -> Background {
        let (top, bottom) = if self.light() {
            (0.84, 0.97)
        } else {
            (1., 0.86)
        };
        linear_gradient(
            180.,
            linear_color_stop(self.text_primary.opacity(top), 0.),
            linear_color_stop(self.text_primary.opacity(bottom), 1.),
        )
    }

    // AppKit already supplies a tinted material behind the renderer.
    fn window_tint(&self, native: bool) -> Hsla {
        if !native {
            return self.bg_window;
        }
        if self.light() {
            // With the measured 48% HUD tint and the sidebar gradient,
            // 61% white leaves about 20% of the blurred desktop visible.
            Hsla {
                a: 0.61,
                ..self.bg_window
            }
        } else {
            self.bg_window.opacity(0.15)
        }
    }

    fn sidebar_stops(&self) -> [Hsla; 2] {
        if self.light() {
            [self.bg_surface.opacity(0.03), self.bg_surface.opacity(0.01)]
        } else {
            [self.accent.opacity(0.035), self.bg_sidebar.opacity(0.2)]
        }
    }

    /// Leave the current row distinct when the pointer moves to its neighbour.
    pub fn sidebar_hover(&self) -> Hsla {
        self.text_primary
            .opacity(if self.light() { 0.03 } else { 0.04 })
    }

    /// A flat tint over glass, shared by navigation and note lists.
    pub fn sidebar_selection(&self) -> Hsla {
        self.text_primary
            .opacity(if self.light() { 0.06 } else { 0.08 })
    }

    /// A subtle highlight near the window controls fading into the backdrop.
    pub fn sidebar_glass(&self) -> Background {
        let [top, bottom] = self.sidebar_stops();
        linear_gradient(
            162.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 0.82),
        )
    }

    fn menu_stops(&self) -> [Hsla; 2] {
        let base = self.popover();
        let highlight = if self.light() {
            gpui::white().opacity(0.72)
        } else {
            self.text_primary.opacity(0.065)
        };
        [base.blend(highlight), base]
    }

    /// Lift the upper edge of a menu while fully covering the text below it.
    pub fn menu_gradient(&self) -> Background {
        let [top, bottom] = self.menu_stops();
        linear_gradient(
            168.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 1.),
        )
    }

    /// The effort scale runs from the active accent towards violet.
    pub fn effort_gradient(&self) -> Background {
        let mut end = self.accent;
        end.h = (end.h + 0.105) % 1.;
        linear_gradient(
            90.,
            linear_color_stop(self.accent, 0.),
            linear_color_stop(end, 1.),
        )
    }

    /// Opaque raised fill for content that floats above text.
    pub fn popover(&self) -> Hsla {
        let mut color = self.bg_raised;
        color.a = 1.0;
        color
    }

    /// The fill of a dialog, which lies on the workspace: as light as the
    /// lightest surface there is, so it does not read as a grey patch on it.
    pub fn dialog(&self) -> Hsla {
        let mut color = self.lifted();
        color.a = 1.0;
        color
    }

    /// The fill of a primary action — Send, Commit, Approve: the text colour,
    /// just short of full strength so hovering it has somewhere to go. The
    /// surface has no hue of its own, so the strongest thing on it is light.
    pub fn primary_fill(&self) -> Hsla {
        self.text_primary.opacity(0.9)
    }

    /// A [`Self::primary_fill`] under the pointer.
    pub fn primary_hover(&self) -> Hsla {
        self.text_primary
    }

    /// A solid base for every non-sidebar panel, including Settings.
    pub fn reading(&self) -> Hsla {
        self.bg_window_opaque()
    }

    /// A project's own colour, for the square beside its name.
    ///
    /// Taken from the name so it is the same on every machine and survives a
    /// restart, at one lightness so that no project is louder than another.
    pub fn project_tint(&self, name: &str) -> Hsla {
        // FNV-1a: the standard hasher is not promised to be stable.
        let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        let hue = (hash % 12) as f32 / 12.;
        if self.light() {
            gpui::hsla(hue, 0.55, 0.42, 1.)
        } else {
            gpui::hsla(hue, 0.50, 0.66, 1.)
        }
    }

    /// The window colour without its translucency, for text and icons drawn
    /// on a [`Self::primary_fill`].
    pub fn bg_window_opaque(&self) -> Hsla {
        let mut color = self.bg_window;
        color.a = 1.0;
        color
    }

    /// A fully transparent fill, for surfaces that should show the window's
    /// glass rather than paint over it.
    fn transparent_surface(&self) -> Hsla {
        let mut color = self.bg_surface;
        color.a = 0.0;
        color
    }

    /// A row under the pointer.
    ///
    /// The text colour at a fraction of itself rather than a grey fill: it
    /// lifts whatever the glass is showing instead of covering it, and it adds
    /// no hue, so colour on this surface always means something.
    pub fn row_hover(&self) -> Hsla {
        self.text_primary
            .opacity(if self.light() { 0.05 } else { 0.06 })
    }

    /// The row you are on.
    pub fn row_active(&self) -> Hsla {
        self.text_primary
            .opacity(if self.light() { 0.09 } else { 0.11 })
    }

    /// A raised control the pointer is over.
    pub fn surface_hover(&self) -> Hsla {
        self.bg_raised.opacity((self.bg_raised.a + 0.14).min(1.0))
    }
}

/// What the app sets macOS's `AppleFontSmoothing` to for itself, given what
/// the user has set, if anything.
///
/// The toolkit thickens glyph strokes by their colour's brightness whenever
/// the key is absent, which is how a Mac ships since 10.14; near-white text
/// on the dark surface then reads as bold. An explicit choice is left alone.
pub fn font_smoothing_override(current: Option<i64>) -> Option<i64> {
    match current {
        Some(_) => None,
        None => Some(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_built_in_themes_parse() {
        for mode in [Mode::Dark, Mode::Light] {
            let tokens = Tokens::load(mode);
            assert!(!tokens.name.is_empty());
            assert_eq!(tokens.radius.window, 12.0);
        }
    }

    #[test]
    fn text_is_drawn_unthickened_unless_the_user_asked_for_smoothing() {
        assert_eq!(font_smoothing_override(None), Some(0));
        assert_eq!(font_smoothing_override(Some(0)), None);
        assert_eq!(font_smoothing_override(Some(2)), None);
    }

    #[test]
    fn there_are_three_corners_inside_the_window() {
        for mode in [Mode::Dark, Mode::Light] {
            let radius = Tokens::load(mode).radius;
            assert_eq!(
                (radius.window, radius.surface, radius.control, radius.mark),
                (12.0, 10.0, 6.0, 4.0)
            );
        }
    }

    /// Every `.rounded…(…)` in `source` that is not one of the three corners,
    /// a circle, none at all, or a glyph drawn by hand (under 3 px).
    fn corners_off_the_scale(source: &str) -> Vec<String> {
        source
            .match_indices(".rounded")
            .filter_map(|(at, _)| {
                let call = &source[at..];
                let open = call.find('(')?;
                let mut depth = 0;
                let close = call[open..].find(|letter| {
                    depth += match letter {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                })?;
                let name = &call[..open];
                let size: String = call[open + 1..open + close]
                    .split_whitespace()
                    .collect::<String>()
                    .trim_end_matches(',')
                    .to_string();
                let side = name.strip_prefix(".rounded").unwrap_or_default();
                let on_scale = match side {
                    "_full" => size.is_empty(),
                    "" | "_t" | "_b" | "_l" | "_r" | "_tl" | "_tr" | "_bl" | "_br" => {
                        ["surface", "control", "mark"]
                            .iter()
                            .any(|kind| size == format!("px(tokens.radius.{kind})"))
                            || size
                                .strip_prefix("px(")
                                .and_then(|size| size.strip_suffix(')'))
                                .and_then(|size| size.parse::<f32>().ok())
                                .is_some_and(|size| size < 3.)
                    }
                    _ => false,
                };
                (!on_scale).then(|| format!("{name}({size})"))
            })
            .collect()
    }

    #[test]
    fn no_view_makes_up_a_corner() {
        fn rust_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_files(&path, found);
                } else if path.extension().is_some_and(|kind| kind == "rs") {
                    found.push(path);
                }
            }
        }
        assert_eq!(
            corners_off_the_scale(concat!(
                ".rounded",
                "(px(tokens.radius.surface + 4.)) .rounded",
                "_lg() .rounded",
                "(px(tokens.radius.mark))"
            )),
            [
                concat!(".rounded", "(px(tokens.radius.surface+4.))"),
                concat!(".rounded", "_lg()")
            ]
        );
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        rust_files(&here.join("../../src"), &mut files);
        rust_files(&here.join(".."), &mut files);
        assert!(files.len() > 20);
        let found: Vec<String> = files
            .iter()
            // This file holds the rule, and what breaks it, as text.
            .filter(|path| !path.ends_with("theme.rs"))
            .flat_map(|path| {
                corners_off_the_scale(&std::fs::read_to_string(path).unwrap())
                    .into_iter()
                    .map(|call| format!("{}: {call}", path.display()))
            })
            .collect();
        assert!(found.is_empty(), "{found:#?}");
    }

    #[test]
    fn appearance_matches_the_file_it_came_from() {
        assert_eq!(Tokens::load(Mode::Dark).appearance, ThemeAppearance::Dark);
        assert_eq!(Tokens::load(Mode::Light).appearance, ThemeAppearance::Light);
    }

    #[test]
    fn menus_mask_the_transcript_but_the_sidebar_shows_the_native_material() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            for fill in colors.menu_stops() {
                assert_eq!(fill.a, 1.);
                assert!(contrast(colors.text_secondary, fill) >= 4.5);
            }
            for tint in colors.sidebar_stops() {
                let through = (1. - colors.window_tint(true).a) * (1. - tint.a);
                if colors.light() {
                    let opacity = 1. - (1. - 0.48) * through;
                    assert!((opacity - 0.80).abs() < 0.005, "{opacity}");
                } else {
                    assert!(through >= 0.86, "{mode:?}: {through}");
                }
            }
        }
    }

    #[test]
    fn sidebar_selection_is_a_subtle_tint_distinct_from_hover() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let selection = colors.sidebar_selection();
            assert!(selection.a >= 2. * colors.sidebar_hover().a);
            assert!(selection.a < colors.row_active().a);
        }
    }

    #[test]
    fn light_sidebar_keeps_secondary_labels_readable_on_frosted_glass() {
        let colors = Tokens::load(Mode::Light).for_sidebar(true).colors;
        // Approximate light HUD material over a black window.
        let glass: Hsla = gpui::rgb(0x767676).into();
        for tint in colors.sidebar_stops() {
            let sidebar = colors.window_tint(true);
            let rail = glass.blend(sidebar).blend(tint);
            for fill in [
                rail,
                rail.blend(colors.sidebar_hover()),
                rail.blend(colors.sidebar_selection()),
            ] {
                for ink in [
                    colors.text_muted,
                    colors.text_secondary,
                    colors.text_primary,
                ] {
                    assert!(contrast(ink, fill) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn what_a_program_prints_can_be_read_on_the_terminal() {
        // The terminal's colours are the theme's own (`terminal_colour` in the
        // shell), so its ground has to be one they were chosen for.
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            for (name, text) in [
                ("primary", colors.text_primary),
                ("secondary", colors.text_secondary),
                ("muted", colors.text_muted),
                ("accent", colors.accent),
                ("working", colors.status_working),
                ("attention", colors.status_attention),
                ("done", colors.status_done),
                ("error", colors.status_error),
            ] {
                let ratio = contrast(text, colors.bg_terminal);
                assert!(ratio >= 4.5, "{mode:?} {name}: {ratio}");
            }
        }
    }

    #[test]
    fn sidebar_keeps_at_least_one_third_of_the_blurred_backdrop() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let through = (1. - colors.bg_window.a) * (1. - colors.bg_sidebar.a);
            assert!(through >= 1. / 3., "{mode:?}: {through}");
        }
    }

    #[test]
    fn the_window_background_is_painted_once() {
        // Regression: `Root` paints `bg.window`, so any full-bleed surface
        // stacked on it must not paint the same translucent colour again. Two
        // coats materially increase opacity and make the glass read as solid.
        let dark = Tokens::load(Mode::Dark);
        let once = dark.colors.bg_window.a;
        let twice = once + (1.0 - once) * once;
        assert!(
            twice - once > 0.15,
            "double-painting must be understood as the failure it is: {twice}"
        );
    }

    #[test]
    fn overlay_tokens_blend_with_their_own_backing() {
        // The sidebar blends with the desktop. Cards inside the workspace
        // blend with the opaque reading surface.
        let dark = Tokens::load(Mode::Dark);
        for (name, colour) in [
            ("bg.window", dark.colors.bg_window),
            ("bg.sidebar", dark.colors.bg_sidebar),
            ("bg.surface", dark.colors.bg_surface),
            ("bg.raised", dark.colors.bg_raised),
        ] {
            assert!(colour.a < 1.0, "{name} must blend with its backing");
        }
    }

    #[test]
    fn every_text_colour_reads_on_every_surface() {
        // `docs/ui.md` §7 promises AA for every pair, in both themes; the
        // muted text is the one that quietly slips under it.
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let window = colors.bg_window_opaque();
            for (surface, fill) in [
                ("bg.window", window),
                ("bg.surface", window.blend(colors.bg_surface)),
                ("bg.raised", window.blend(colors.bg_raised)),
                ("a tray", window.blend(colors.tray())),
                (
                    "a card in a tray",
                    window.blend(colors.tray()).blend(colors.lifted()),
                ),
            ] {
                for (name, text) in [
                    ("text.primary", colors.text_primary),
                    ("text.secondary", colors.text_secondary),
                    ("text.muted", colors.text_muted),
                    ("accent", colors.accent),
                    ("status.working", colors.status_working),
                    ("status.attention", colors.status_attention),
                    ("status.done", colors.status_done),
                    ("status.error", colors.status_error),
                ] {
                    let contrast = contrast(text, fill);
                    assert!(
                        contrast >= 4.5,
                        "{mode:?}: {name} on {surface} is {contrast:.2}:1"
                    );
                }
            }
        }
    }

    #[test]
    fn a_status_word_reads_on_its_own_wash() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let window = colors.bg_window_opaque();
            let tray = window.blend(colors.tray());
            for (surface, fill) in [
                ("the window", window),
                ("a tray", tray),
                ("a card", tray.blend(colors.lifted())),
            ] {
                for (name, status) in [
                    ("status.working", colors.status_working),
                    ("status.attention", colors.status_attention),
                    ("status.done", colors.status_done),
                    ("status.error", colors.status_error),
                ] {
                    let contrast = contrast(status, fill.blend(colors.wash(status)));
                    assert!(
                        contrast >= 4.5,
                        "{mode:?}: {name} on {surface} is {contrast:.2}:1"
                    );
                }
            }
        }
    }

    #[test]
    fn a_card_is_nearer_than_the_tray_it_lies_in() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let tray = colors.bg_window_opaque().blend(colors.tray());
            let card = tray.blend(colors.lifted());
            assert!(card.l > tray.l + 0.02, "{mode:?}: {} {}", card.l, tray.l);
        }
    }

    #[test]
    fn an_answer_holds_against_any_desktop_behind_the_glass() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let fill = colors.reading();
            assert_eq!(fill.a, 1., "{mode:?} must fully mask the desktop");
            assert!(colors.window_tint(true).a < 1.);
            for (name, text) in [
                ("text.primary", colors.text_primary),
                ("text.secondary", colors.text_secondary),
            ] {
                let contrast = contrast(text, fill);
                assert!(contrast >= 4.5, "{mode:?}: {name} is {contrast:.2}:1");
            }
        }
    }

    #[test]
    fn a_row_is_lifted_without_a_hue_of_its_own() {
        // Rows are told apart by the space between them; the one being pointed
        // at only needs lifting. A hue there would compete with the colours
        // that mean something, and a heavy fill turns glass into cardboard.
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            let (hover, active) = (colors.row_hover(), colors.row_active());
            let text = colors.text_primary;
            assert_eq!((hover.h, hover.s, hover.l), (text.h, text.s, text.l));
            assert!(hover.a < active.a, "the row you are on is the stronger one");
            assert!(active.a < 0.2, "a tint, not a fill");
        }
    }

    #[test]
    fn the_surfaces_have_no_hue() {
        for mode in [Mode::Dark, Mode::Light] {
            let colors = Tokens::load(mode).colors;
            for colour in [
                colors.bg_window,
                colors.bg_sidebar,
                colors.bg_surface,
                colors.bg_raised,
                colors.text_primary,
                colors.text_secondary,
                colors.text_muted,
            ] {
                let rgb = Rgba::from(colour);
                let spread = rgb.r.max(rgb.g).max(rgb.b) - rgb.r.min(rgb.g).min(rgb.b);
                assert!(spread < 0.04, "{mode:?}: {rgb:?} reads as a colour");
            }
        }
    }

    #[test]
    fn a_projects_colour_is_its_own_and_does_not_change() {
        let colors = Tokens::load(Mode::Dark).colors;
        assert_eq!(colors.project_tint("ginka"), colors.project_tint("ginka"));
        let hues: std::collections::BTreeSet<u32> = ["ginka", "comet", "aurora", "nebula", "halo"]
            .iter()
            .map(|name| (colors.project_tint(name).h * 100.) as u32)
            .collect();
        assert!(hues.len() >= 3, "neighbours are told apart: {hues:?}");
    }

    #[test]
    fn system_appearance_defers_to_the_os_but_an_explicit_choice_wins() {
        assert_eq!(
            Mode::resolve(Appearance::System, WindowAppearance::Dark),
            Mode::Dark
        );
        assert_eq!(
            Mode::resolve(Appearance::System, WindowAppearance::VibrantLight),
            Mode::Light
        );
        // An explicit choice ignores the OS entirely.
        assert_eq!(
            Mode::resolve(Appearance::Light, WindowAppearance::Dark),
            Mode::Light
        );
        assert_eq!(
            Mode::resolve(Appearance::Dark, WindowAppearance::Light),
            Mode::Dark
        );
    }

    #[test]
    fn the_toggle_switches_to_the_other_mode_from_whatever_is_on_screen() {
        assert_eq!(
            toggled(Appearance::Dark, WindowAppearance::Light),
            Appearance::Light
        );
        assert_eq!(
            toggled(Appearance::Light, WindowAppearance::Dark),
            Appearance::Dark
        );
        // From System, it leaves what the OS shows, and says so explicitly.
        assert_eq!(
            toggled(Appearance::System, WindowAppearance::Dark),
            Appearance::Light
        );
        assert_eq!(
            toggled(Appearance::System, WindowAppearance::VibrantLight),
            Appearance::Dark
        );
    }

    #[test]
    fn hex_rejects_malformed_input() {
        assert!(parse_hex("#FFF").is_err());
        assert!(parse_hex("#GGGGGG").is_err());
        assert!(parse_hex("#11223344").is_ok());
    }
}
