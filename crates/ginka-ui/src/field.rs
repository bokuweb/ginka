//! Text fields whose focus is a hairline rather than a ring.
//!
//! The toolkit marks a focused field with a 3px ring painted outside its 1px
//! border, which at this UI's density reads as a heavy outline. Buttons keep
//! that ring — a ghost button has no border to tint — so the theme leaves it
//! on and fields opt out here instead.

use gpui::{
    App, Div, Entity, Focusable as _, IntoElement, ParentElement as _, RenderOnce, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, Sizable as _,
    checkbox::Checkbox,
    input::{Input, InputState},
};

/// Draw an outline around a checkbox that carries no label.
///
/// The toolkit draws an empty box in the border colour of fields, which the
/// theme hides so that a field disappears into its card. An empty box has to
/// be seen to be ticked.
pub fn outlined(checkbox: Checkbox, checked: bool, cx: &App) -> impl IntoElement + use<> {
    let tokens = crate::theme::Tokens::global(cx);
    let colors = tokens.colors();
    div()
        .flex_shrink_0()
        .rounded(px(tokens.radius.mark))
        .border_1()
        .border_color(if checked {
            gpui::transparent_black()
        } else {
            colors.text_muted
        })
        .child(checkbox)
}

/// The outline of a field in a dialog, or of a group that is filled in like
/// one, tinted while it has the focus.
pub fn boxed(focused: bool, cx: &App) -> Div {
    let tokens = crate::theme::Tokens::global(cx);
    div()
        .w_full()
        .rounded(px(tokens.radius.control))
        .border_1()
        .border_color(if focused {
            cx.theme().ring
        } else {
            tokens.colors().border_strong
        })
}

/// A single-line field that shows focus by tinting its own border.
#[derive(IntoElement)]
pub struct Field {
    state: Entity<InputState>,
    disabled: bool,
    in_toolbar: bool,
    in_dialog: bool,
    in_card: bool,
    leading: Option<Icon>,
}

/// A [`Field`] over `state`.
pub fn input(state: &Entity<InputState>) -> Field {
    Field {
        state: state.clone(),
        disabled: false,
        in_toolbar: false,
        in_dialog: false,
        in_card: false,
        leading: None,
    }
}

impl Field {
    /// Disable editing while keeping the field's shared focus treatment.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// In a toolbar: as tall as the small buttons beside it, and filled, since
    /// there is no card there for a bare field to lie in.
    pub fn in_toolbar(mut self) -> Self {
        self.in_toolbar = true;
        self
    }

    /// In a dialog: outlined, since it lies on the dialog itself, and taller.
    pub fn in_dialog(mut self) -> Self {
        self.in_dialog = true;
        self
    }

    /// In a card of settings: outlined as in a dialog, and as tall as the
    /// button beside it.
    pub fn in_card(mut self) -> Self {
        self.in_card = true;
        self
    }

    /// A mark before the text, in a cell of its own ([`Self::in_dialog`]).
    pub fn leading(mut self, icon: Icon) -> Self {
        self.leading = Some(icon);
        self
    }
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focused = self
            .state
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        if self.in_dialog || self.in_card {
            let (height, text) = match self.in_dialog {
                true => (36., 13.),
                false => (30., 12.5),
            };
            return boxed(focused, cx)
                .h(px(height))
                .flex()
                .items_center()
                .children(self.leading.map(|icon| {
                    let colors = crate::theme::Tokens::global(cx).colors();
                    div()
                        .h_full()
                        .w(px(36.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_r_1()
                        .border_color(colors.border_subtle)
                        .child(icon.with_size(px(15.)).text_color(colors.text_secondary))
                }))
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.state)
                            .appearance(false)
                            .focus_bordered(false)
                            .disabled(self.disabled)
                            .px(px(10.))
                            .text_size(px(text)),
                    ),
                )
                .into_any_element();
        }
        let fill = crate::theme::Tokens::global(cx).colors().row_hover();
        Input::new(&self.state)
            .disabled(self.disabled)
            .focus_bordered(false)
            .when(self.in_toolbar, |input| input.small().bg(fill))
            .when(focused, |input| input.border_color(cx.theme().ring))
            .into_any_element()
    }
}
