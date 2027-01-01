//! Pieces of window chrome that appear in more than one place, so the same
//! thing looks the same wherever it is: a tab in the conversation strip, the
//! right panel, the terminal and the editor is one shape (`docs/ui.md` §2).

use crate::Tokens;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Div, ElementId, InteractiveElement as _, ParentElement as _, SharedString, Stateful,
    StyleRefinement, Styled as _, div, px,
};
use gpui_component::text::TextViewStyle;
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex};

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
        .rounded(px(tokens.radius.row - 1.))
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

/// How tall a tab is.
pub const TAB_HEIGHT: f32 = 26.;

/// A tab: a rounded row; the one in front is a card, filled and outlined.
///
/// The caller adds what the tab holds — usually [`tab_icon`], [`tab_label`]
/// and [`tab_close`] — and what a press does.
pub fn tab(id: impl Into<ElementId>, active: bool, cx: &App) -> Stateful<Div> {
    let tokens = Tokens::global(cx);
    let colors = tokens.colors();
    let (hover, active_bg, active_border) =
        (colors.row_hover(), colors.bg_surface, colors.border_subtle);
    h_flex()
        .id(id)
        .h(px(TAB_HEIGHT))
        .flex_shrink_0()
        .pl(px(8.))
        .pr(px(4.))
        .gap(px(6.))
        .items_center()
        .rounded(px(tokens.radius.row))
        .text_size(px(12.5))
        .text_color(if active {
            colors.text_primary
        } else {
            colors.text_secondary
        })
        .cursor_pointer()
        // Every tab carries a hairline, clear unless it is in front, so the
        // one in front is no bigger than the rest.
        .border_1()
        .border_color(if active {
            active_border
        } else {
            gpui::transparent_black()
        })
        .when(active, |this| this.bg(active_bg))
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
        .rounded(px(tokens.radius.control()))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .child(
            Icon::new(IconName::Close)
                .with_size(px(11.))
                .text_color(colors.text_muted),
        )
}
