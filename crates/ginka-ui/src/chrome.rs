//! Pieces of window chrome that appear in more than one place, so the same
//! thing looks the same wherever it is: a tab in the conversation strip, the
//! right panel, the terminal and the editor is one shape (`docs/ui.md` §2).

use crate::{Tokens, theme::Colors};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Stateful, StyleRefinement, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::switch::Switch;
use gpui_component::text::TextViewStyle;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, h_flex, v_flex,
};

/// A project's square: its initials in its own colour on a wash of it, the
/// same beside its heading, in the breadcrumb and on the home screen.
pub fn project_mark(name: &str, label: &str, cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    let tint = tokens.colors().project_tint(name);
    let letters = crate::workspace::monogram(label);
    div()
        .size(px(18.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(tokens.radius.mark))
        .bg(tint.opacity(0.18))
        .text_size(px(if letters.chars().count() > 1 {
            8.5
        } else {
            10.
        }))
        .line_height(px(18.))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(tint)
        .child(letters)
}

/// How an agent's markdown is set: tables ruled by a hairline under each row
/// with no box, no column lines and no fill, so a table reads as part of the
/// answer rather than as a widget dropped into it.
pub fn answer_style(cx: &App) -> TextViewStyle {
    let theme = cx.theme();
    let plain = StyleRefinement::default;
    TextViewStyle {
        highlight_theme: theme.highlight_theme.clone(),
        is_dark: theme.is_dark(),
        inline_code: gpui::HighlightStyle {
            background_color: Some(Tokens::global(cx).colors().code_bg),
            ..Default::default()
        },
        ..TextViewStyle::default()
    }
    .table(
        plain()
            .bg(gpui::transparent_black())
            .border_0()
            .rounded(px(0.)),
    )
    .table_head(plain().font_weight(gpui::FontWeight::SEMIBOLD))
    .table_cell(plain().border_r_0().pl(px(0.)).pr(px(16.)).py(px(7.)))
}

/// What a status word is about, which decides its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Nothing is asked of the reader.
    Quiet,
    /// An agent is on it.
    Working,
    /// It waits on the reader.
    Attention,
    /// It went well, or is there to be looked at.
    Done,
    /// It went wrong.
    Failed,
}

impl Tone {
    /// The colour the word is written in.
    pub fn color(self, colors: &Colors) -> Hsla {
        match self {
            Self::Quiet => colors.text_muted,
            Self::Working => colors.status_working,
            Self::Attention => colors.status_attention,
            Self::Done => colors.status_done,
            Self::Failed => colors.status_error,
        }
    }
}

/// A status as a word on a wash of its own colour. The word is what says it;
/// the colour is what finds it in a list.
pub fn pill(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    let color = tone.color(colors);
    div()
        .flex_shrink_0()
        .px(px(7.))
        .rounded(px(tokens.radius.mark))
        .bg(if tone == Tone::Quiet {
            colors.row_hover()
        } else {
            colors.wash(color)
        })
        .text_size(px(11.))
        .line_height(px(18.))
        .font_medium()
        .text_color(color)
        .child(label.into())
}

/// A status as a dot and a word, for a list where a [`pill`] on every other
/// row would be all there is to see.
pub fn dotted(label: impl Into<SharedString>, tone: Tone, cx: &App) -> Div {
    let color = tone.color(Tokens::global(cx).colors());
    h_flex()
        .flex_shrink_0()
        .gap(px(5.))
        .items_center()
        .text_size(px(11.))
        .line_height(px(18.))
        .font_medium()
        .text_color(color)
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(label.into())
}

/// What a list or a panel says while it holds nothing: a mark on a tile, what
/// is missing, a line on what will show up, and the first step where the
/// reader can take one. Fills the room it is given.
pub fn empty(
    icon: Icon,
    title: impl Into<SharedString>,
    hint: Option<SharedString>,
    action: Option<AnyElement>,
    cx: &App,
) -> Div {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    v_flex()
        .flex_1()
        .w_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .px_8()
        .py_6()
        .child(
            div()
                .size(px(34.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens.radius.control))
                .bg(colors.tray())
                .child(icon.size(px(16.)).text_color(colors.text_muted)),
        )
        .child(
            v_flex()
                .max_w(px(280.))
                .gap(px(4.))
                .items_center()
                .text_center()
                .child(
                    div()
                        .text_size(px(13.))
                        .font_medium()
                        .text_color(colors.text_secondary)
                        .child(title.into()),
                )
                .children(
                    hint.map(|hint| div().text_xs().text_color(colors.text_muted).child(hint)),
                ),
        )
        .children(action)
}

/// How many lines were added and removed, leaving out the side that is zero.
pub fn line_counts(added: u32, removed: u32, cx: &App) -> Div {
    let colors = Tokens::global(cx).colors();
    h_flex()
        .flex_shrink_0()
        .gap(px(6.))
        .text_xs()
        .when(added > 0, |this| {
            this.child(
                div()
                    .text_color(colors.status_done)
                    .child(format!("+{added}")),
            )
        })
        .when(removed > 0, |this| {
            this.child(
                div()
                    .text_color(colors.status_error)
                    .child(format!("-{removed}")),
            )
        })
}

/// On or off, for a setting that is one or the other. `name` is the setting,
/// for a screen reader.
pub fn switch(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Switch {
    Switch::new(id)
        // In ink rather than the accent: a page of these is mostly on, and
        // none of them is asking for anything.
        .color(Tokens::global(cx).colors().text_primary)
        .small()
        .checked(on)
        .accessibility_label(name)
}

/// How many there are, beside the name of what is counted.
pub fn count(count: usize, cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    div()
        .flex_shrink_0()
        .min_w(px(18.))
        .px(px(5.))
        .rounded(px(tokens.radius.mark))
        .bg(tokens.colors().row_hover())
        .text_size(px(11.))
        .line_height(px(18.))
        .text_center()
        .text_color(tokens.colors().text_muted)
        .child(count.to_string())
}

/// A key to press, as the key itself.
pub fn key_cap(key: impl Into<SharedString>, cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    div()
        .flex_shrink_0()
        .min_w(px(18.))
        .px(px(5.))
        .rounded(px(tokens.radius.mark))
        .border_1()
        .border_color(tokens.colors().border_subtle)
        .bg(tokens.colors().row_hover())
        .text_size(px(11.))
        .line_height(px(16.))
        .text_center()
        .text_color(tokens.colors().text_muted)
        .child(key.into())
}

/// How far a card stands in from the edge of its tray.
pub const TRAY_INSET: f32 = 4.;

/// A recess that holds a card, with room above or below it for what the card
/// is and what can be done with it. Put [`tray_head`] and [`card`] in it.
pub fn tray(cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    v_flex()
        .w_full()
        .p(px(TRAY_INSET))
        .rounded(px(tokens.radius.surface))
        .bg(tokens.colors().tray())
}

/// The object in a [`tray`]: the nearest surface there is, with a hairline
/// and the shadow it casts.
pub fn card(cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    v_flex()
        .w_full()
        .rounded(px(tokens.radius.control))
        .bg(tokens.colors().lifted())
        .shadow(tokens.colors().lift_shadow())
}

/// The line over a [`tray`]'s card: what it holds. The caller adds what goes
/// at the right, after the name has taken the room.
pub fn tray_head(title: impl Into<SharedString>, cx: &App) -> Div {
    let colors = Tokens::global(cx).colors();
    h_flex()
        .w_full()
        .min_h(px(32.))
        .pl(px(10.))
        .pr(px(6.))
        .gap_2()
        .items_center()
        .text_size(px(12.5))
        .line_height(px(18.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_medium()
                .text_color(colors.text_secondary)
                .child(title.into()),
        )
}

/// A titled card: a [`tray`] with its [`tray_head`] and one [`card`] around
/// `body`.
/// `action` is what can be done to the whole of it, at the heading's right.
pub fn section(
    title: impl Into<SharedString>,
    action: Option<AnyElement>,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    tray(cx)
        .child(tray_head(title, cx).children(action))
        .child(card(cx).px_4().py_1().child(body))
}

/// A dialog and the window dimmed behind it, which takes no clicks.
///
/// Every dialog is put together the same way: [`dialog_head`], a [`labelled`]
/// part for each thing it asks, and at its foot, to the right, the one button
/// that does what the title says. Closing it is the cross or Escape.
pub fn dialog_over(dialog: impl IntoElement, cx: &App) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .px_4()
        .flex()
        .justify_center()
        .items_start()
        .occlude()
        .bg(Tokens::global(cx).colors().bg_window.opacity(0.5))
        .child(dialog)
}

/// The dialog itself, `width` wide where the window has the room.
pub fn dialog(id: impl Into<ElementId>, width: f32, cx: &App) -> Stateful<Div> {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    v_flex()
        .id(id)
        .occlude()
        .mt(px(120.))
        .w(px(width))
        .max_w_full()
        .p_5()
        .gap_4()
        .rounded(px(tokens.radius.surface))
        .bg(colors.popover())
        .border_1()
        .border_color(colors.border_subtle)
        .shadow(colors.float_shadow())
}

/// What a dialog is for, and the cross that closes it.
pub fn dialog_head(
    title: impl Into<SharedString>,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(16.))
                .line_height(px(24.))
                .font_medium()
                .text_color(Tokens::global(cx).colors().text_primary)
                .child(title.into()),
        )
        .child(
            Button::new("dialog-close")
                .ghost()
                .compact()
                .small()
                .icon(IconName::Close)
                .tooltip(rust_i18n::t!("dialog.close").to_string())
                .on_click(move |event, window, cx| {
                    // Return on the cross must not submit the dialog as well.
                    cx.stop_propagation();
                    close(event, window, cx)
                }),
        )
}

/// A part of a dialog under its name.
pub fn labelled(label: impl IntoElement, body: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .w_full()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(Tokens::global(cx).colors().text_primary)
                .child(label),
        )
        .child(body)
}

/// What a dialog says beside its fields: a hint, or what went wrong.
pub fn dialog_note(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_xs().text_color(color).child(text.into())
}

/// A dialog's last line, its button at the right.
pub fn dialog_foot() -> Div {
    h_flex().w_full().justify_end().gap_2()
}

/// The track a few [`segment`]s share.
pub fn segmented(cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    h_flex()
        .flex_shrink_0()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(tokens.radius.control))
        .bg(tokens.colors().tray())
}

/// One choice of a few, only one of which holds. The one that does is lifted
/// off the track.
pub fn segment(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    on: bool,
    cx: &App,
) -> Stateful<Div> {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    let ink = colors.text_primary;
    let ring = colors.accent.opacity(0.55);
    div()
        .id(id)
        // Reached with Tab and pressed with Enter or Space, as a button is.
        .tab_index(0)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(move |this| this.border_color(ring))
        .px(px(9.))
        .rounded(px(tokens.radius.mark))
        .text_size(px(12.))
        .line_height(px(22.))
        .font_medium()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(if on { ink } else { colors.text_muted })
        .map(|this| match on {
            true => this.bg(colors.lifted()).shadow(colors.lift_shadow()),
            false => this.hover(move |this| this.text_color(ink)),
        })
        .child(label.into())
}

/// An icon on a small tile of its own, for a row that names a thing rather
/// than an action.
pub fn icon_tile(icon: Icon, cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    div()
        .size(px(24.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(tokens.radius.control))
        .bg(colors.lifted())
        .shadow(colors.lift_shadow())
        .child(icon.with_size(px(13.)).text_color(colors.text_secondary))
}

/// How tall a tab is.
pub const TAB_HEIGHT: f32 = 26.;

/// A tab: a rounded row; the one in front is a card, filled and outlined.
///
/// The caller adds what the tab holds — usually [`tab_icon`], [`tab_label`]
/// and [`tab_close`] — and what a press does.
pub fn tab(id: impl Into<ElementId>, active: bool, cx: &App) -> Stateful<Div> {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    let hover = colors.row_hover();
    h_flex()
        .id(id)
        .h(px(TAB_HEIGHT))
        .flex_shrink_0()
        .pl(px(8.))
        .pr(px(4.))
        .gap(px(6.))
        .items_center()
        .rounded(px(tokens.radius.control))
        .text_size(px(12.5))
        .text_color(if active {
            colors.text_primary
        } else {
            colors.text_secondary
        })
        .cursor_pointer()
        .when(active, |this| {
            this.bg(colors.lifted()).shadow(colors.lift_shadow())
        })
        .when(!active, |this| this.hover(move |this| this.bg(hover)))
}

/// A tab's mark, quieter than its label.
pub fn tab_icon(icon: Icon, active: bool, cx: &App) -> Icon {
    let colors = Tokens::global(cx).colors();
    icon.with_size(px(13.)).text_color(if active {
        colors.text_secondary
    } else {
        colors.text_muted
    })
}

/// A tab's name, cut short at the end rather than widening the strip.
pub fn tab_label(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

/// A tab's close control; the caller says what closing does.
pub fn tab_close(id: impl Into<ElementId>, cx: &App) -> Stateful<Div> {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    let hover = colors.row_active();
    div()
        .id(id)
        .flex_shrink_0()
        .p(px(2.))
        .rounded(px(tokens.radius.mark))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(
            Icon::new(IconName::Close)
                .with_size(px(11.))
                .text_color(colors.text_muted),
        )
}
