//! Text fields whose focus is a hairline rather than a ring.
//!
//! The toolkit marks a focused field with a 3px ring painted outside its 1px
//! border, which at this UI's density reads as a heavy outline. Buttons keep
//! that ring — a ghost button has no border to tint — so the theme leaves it
//! on and fields opt out here instead.

use gpui::{
    App, Entity, Focusable as _, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    checkbox::Checkbox,
    input::{Input, InputState},
};

/// Draw an outline around a checkbox that carries no label.
///
/// The toolkit draws an empty box in the border colour of fields, which the
/// theme hides so that a field disappears into its card. An empty box has to
/// be seen to be ticked.
pub fn outlined(checkbox: Checkbox, checked: bool, cx: &App) -> impl IntoElement + use<> {
    let colors = crate::theme::Tokens::global(cx).colors();
    div()
        .flex_shrink_0()
        .rounded(px(5.))
        .border_1()
        .border_color(if checked {
            gpui::transparent_black()
        } else {
            colors.text_muted
        })
        .child(checkbox)
}

/// A single-line field that shows focus by tinting its own border.
#[derive(IntoElement)]
pub struct Field {
    state: Entity<InputState>,
    disabled: bool,
    in_toolbar: bool,
}

/// A [`Field`] over `state`.
pub fn input(state: &Entity<InputState>) -> Field {
    Field {
        state: state.clone(),
        disabled: false,
        in_toolbar: false,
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
}

impl RenderOnce for Field {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focused = self
            .state
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx);
        let fill = crate::theme::Tokens::global(cx).colors().row_hover();
        Input::new(&self.state)
            .disabled(self.disabled)
            .focus_bordered(false)
            .when(self.in_toolbar, |input| input.small().bg(fill))
            .when(focused, |input| input.border_color(cx.theme().ring))
    }
}
