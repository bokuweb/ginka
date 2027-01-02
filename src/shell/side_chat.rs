//! The card an aside is read in, over the conversation it was asked from.

use super::*;
use ginka_protocol::model::{Session, SideKind};
use ginka_ui::side_chat::{self, Line};

/// An aside open over the conversation on screen.
pub(super) struct SideChat {
    /// The aside itself.
    session: SessionId,
    /// The conversation it was opened over; the card is put away with it.
    over: SessionId,
    title: String,
    kind: SideKind,
    state: SessionState,
    transcript: Transcript,
    scroll: ScrollHandle,
    error: Option<String>,
}

impl SideChat {
    fn is_working(&self) -> bool {
        matches!(self.state, SessionState::Starting | SessionState::Running)
    }
}

/// Whether `text` asks something aside, which is possible whatever the
/// conversation is doing: working, or waiting for an answer itself.
pub(super) fn is_aside(text: &str) -> bool {
    use ginka_core::conversation_commands::{Command, parse};
    matches!(parse(text), Some(Command::Side(_) | Command::Btw(_)))
}

/// What an aside is called, by the command that starts it.
pub(super) fn kind_label(kind: SideKind) -> String {
    match kind {
        SideKind::Side => rust_i18n::t!("side_chat.side").to_string(),
        SideKind::Btw => rust_i18n::t!("side_chat.btw").to_string(),
    }
}

impl Shell {
    /// Show `session` in a card over the conversation on screen.
    pub(super) fn open_side_chat(
        &mut self,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(over), Some(side)) = (self.shown_session().cloned(), &session.side_of) else {
            return;
        };
        let id = session.id.clone();
        self.side_chat = Some(SideChat {
            session: id.clone(),
            over,
            title: session.title.clone().unwrap_or_default(),
            kind: side.kind,
            state: self
                .session_states
                .get(&id)
                .copied()
                .unwrap_or(session.state),
            transcript: Transcript::new(),
            scroll: ScrollHandle::new(),
            error: None,
        });
        self.side_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        // `/side` with no question waits for one.
        if session.state == SessionState::Idle {
            self.side_input.focus_handle(cx).focus(window, cx);
        }
        if !self
            .workspace_sessions
            .iter()
            .any(|listed| listed.id == session.id)
        {
            self.workspace_sessions.push(session);
        }
        self.read_side_chat(id, cx);
        cx.notify();
    }

    /// Read an open aside's latest page afresh.
    fn read_side_chat(&self, session: SessionId, cx: &mut Context<Self>) {
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = session.clone();
            let entries = cx
                .background_spawn(async move {
                    link.transcript_tail(&asked, None, TRANSCRIPT_PAGE).await
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(side) = this
                    .side_chat
                    .as_mut()
                    .filter(|side| side.session == session)
                else {
                    return;
                };
                // What was pushed while this was read may have gone further.
                let reached = entries.last().map_or(0, |entry| entry.seq);
                if side.transcript.first_seq() == 1 && side.transcript.cursor() > reached {
                    return;
                }
                side.transcript =
                    Transcript::starting_at(entries.first().map_or(1, |entry| entry.seq));
                side.transcript.extend(&entries);
                side.scroll.scroll_to_bottom();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Fold what an open aside just said into its card.
    pub(super) fn side_chat_said(
        &mut self,
        session: &SessionId,
        entry: &TranscriptEntry,
        cx: &mut Context<Self>,
    ) {
        let Some(side) = self
            .side_chat
            .as_mut()
            .filter(|side| &side.session == session)
        else {
            return;
        };
        // Following stops where the reader scrolled up to.
        let at_foot = side.scroll.max_offset().y + side.scroll.offset().y < px(24.);
        match side.transcript.apply(entry) {
            Applied::Added => {
                if at_foot {
                    side.scroll.scroll_to_bottom();
                }
                cx.notify();
            }
            Applied::AlreadySeen => {}
            Applied::Gap { .. } => self.read_side_chat(session.clone(), cx),
        }
    }

    /// Note that an open aside started or stopped working.
    pub(super) fn side_chat_state(
        &mut self,
        session: &SessionId,
        state: SessionState,
        cx: &mut Context<Self>,
    ) {
        if let Some(side) = self
            .side_chat
            .as_mut()
            .filter(|side| &side.session == session)
        {
            side.state = state;
            cx.notify();
        }
    }

    /// Send what the card's field holds to the aside.
    pub(super) fn send_to_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.side_input.read(cx).value().trim().to_string();
        let Some(side) = self.side_chat.as_mut().filter(|_| !text.is_empty()) else {
            return;
        };
        side.error = None;
        side.scroll.scroll_to_bottom();
        let session = side.session.clone();
        self.side_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
        let link = self.link.clone();
        cx.spawn_in(window, async move |this, cx| {
            let asked = session.clone();
            let sending = text.clone();
            let sent = cx
                .background_spawn(async move { link.send_message(&asked, sending).await })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.side_chat.as_ref().map(|side| &side.session) != Some(&session) {
                    return;
                }
                match sent {
                    // An aside to the aside takes its place in the card.
                    Ok(Some(child)) => this.open_side_chat(child, window, cx),
                    Ok(None) => {}
                    Err(error) => {
                        if this.side_input.read(cx).value().is_empty() {
                            this.side_input
                                .update(cx, |state, cx| state.set_value(text, window, cx));
                        }
                        if let Some(side) = this.side_chat.as_mut() {
                            side.error = Some(error);
                        }
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn stop_side_chat(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.side_chat.as_ref().map(|side| side.session.clone()) else {
            return;
        };
        let link = self.link.clone();
        cx.background_spawn(async move { link.cancel_session(&session).await })
            .detach();
    }

    fn close_side_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.side_chat = None;
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Cite an aside in the prompt, which hands the agent what it came to.
    fn cite_side_chat(
        &mut self,
        session: &SessionId,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let citation = ginka_ui::mentions::citation(session, title, None);
        let draft = self.composer.read(cx).value().to_string();
        let gap = if draft.is_empty() || draft.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        self.fill_composer(format!("{draft}{gap}@{citation} "), window, cx);
        self.composer.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The aside open over the conversation, above the composer.
    pub(super) fn side_chat_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let side = self
            .side_chat
            .as_ref()
            .filter(|side| Some(&side.over) == self.shown_session())?;
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        let lines = side_chat::lines(&side.transcript);
        let answered = lines.iter().any(|line| matches!(line, Line::Answered(_)));
        let empty = lines.is_empty();
        let said: Vec<AnyElement> = lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| match line {
                Line::Asked(text) => div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text_primary)
                    .child(text.to_string())
                    .into_any_element(),
                Line::Answered(text) => div()
                    .text_sm()
                    .text_color(colors.text_secondary)
                    .child(
                        TextView::markdown(("side-chat", index), text.to_string())
                            .style(chrome::answer_style(cx))
                            .selectable(true),
                    )
                    .into_any_element(),
                Line::Waiting(text) => v_flex()
                    .gap_1()
                    .text_sm()
                    .child(
                        div()
                            .text_color(colors.text_primary)
                            .child(text.to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child(rust_i18n::t!("side_chat.waiting").to_string()),
                    )
                    .into_any_element(),
                Line::Failed(summary) => div()
                    .text_xs()
                    .text_color(colors.status_error)
                    .child(summary.map_or_else(
                        || rust_i18n::t!("side_chat.failed").to_string(),
                        str::to_string,
                    ))
                    .into_any_element(),
            })
            .collect();
        let open = side.session.clone();
        let cited = side.session.clone();
        let title = side.title.clone();
        let working = side.is_working();
        Some(
            v_flex()
                .id("side-chat")
                .w_full()
                .px_3()
                .py_2()
                .gap_2()
                .rounded(px(tokens.radius.surface))
                .bg(colors.bg_surface)
                .border_1()
                .border_color(colors.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(colors.text_secondary)
                                .child(kind_label(side.kind)),
                        )
                        .children(working.then(|| {
                            Button::new("side-chat-stop")
                                .ghost()
                                .xsmall()
                                .loading(true)
                                .label(rust_i18n::t!("side_chat.stop").to_string())
                                .on_click(cx.listener(|this, _, _, cx| this.stop_side_chat(cx)))
                        }))
                        .children((answered && !working).then(|| {
                            Button::new("side-chat-cite")
                                .ghost()
                                .xsmall()
                                .label(rust_i18n::t!("side_chat.add").to_string())
                                .tooltip(rust_i18n::t!("side_chat.add.tooltip").to_string())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.cite_side_chat(&cited, &title, window, cx)
                                }))
                        }))
                        .child(
                            Button::new("side-chat-open")
                                .ghost()
                                .xsmall()
                                .label(rust_i18n::t!("side_chat.open").to_string())
                                .tooltip(rust_i18n::t!("side_chat.open.tooltip").to_string())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.side_chat = None;
                                    this.show_conversation(&open, cx)
                                })),
                        )
                        .child(
                            Button::new("side-chat-close")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Close)
                                .accessibility_label(rust_i18n::t!("side_chat.close").to_string())
                                .tooltip(rust_i18n::t!("side_chat.close.tooltip").to_string())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_side_chat(window, cx)
                                })),
                        ),
                )
                .children((!empty).then(|| {
                    v_flex()
                        .id("side-chat-said")
                        .w_full()
                        .max_h(px(280.))
                        .gap_2()
                        .overflow_y_scroll()
                        .track_scroll(&side.scroll)
                        .children(said)
                }))
                .child(ginka_ui::field::input(&self.side_input))
                .children(
                    side.error
                        .clone()
                        .map(|error| div().text_xs().text_color(colors.status_error).child(error)),
                )
                .into_any_element(),
        )
    }

    /// Over an aside opened whole: what it belongs to, and the way back.
    pub(super) fn side_chat_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.shown_session()?;
        let (parent, kind) = side_chat::belongs_to(&self.workspace_sessions, shown)?;
        // Moved to another workspace since, it is not one step back.
        let main = self
            .workspace_sessions
            .iter()
            .find(|session| &session.id == parent)?;
        let tokens = Tokens::global(cx).clone();
        let title = main.title.clone().unwrap_or_else(|| main.id.to_string());
        let back = main.id.clone();
        let home = main.id.clone();
        let aside = shown.clone();
        let aside_title = self
            .session
            .as_ref()
            .map(|row| row.title.to_string())
            .unwrap_or_default();
        Some(
            h_flex()
                .id("side-chat-banner")
                .w_full()
                .gap_1()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(tokens.colors().text_secondary)
                        .child(
                            rust_i18n::t!("side_chat.of", kind = kind_label(kind), title = title)
                                .to_string(),
                        ),
                )
                .child(
                    Button::new("side-chat-banner-cite")
                        .ghost()
                        .xsmall()
                        .label(rust_i18n::t!("side_chat.add").to_string())
                        .tooltip(rust_i18n::t!("side_chat.add.tooltip").to_string())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_conversation(&home, cx);
                            this.cite_side_chat(&aside, &aside_title, window, cx)
                        })),
                )
                .child(
                    Button::new("side-chat-back")
                        .ghost()
                        .xsmall()
                        .label(rust_i18n::t!("side_chat.back").to_string())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.show_conversation(&back, cx)),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::is_aside;

    #[test]
    fn only_the_two_aside_commands_are_asked_aside() {
        assert!(is_aside("/btw what is this?"));
        assert!(is_aside("  /side"));
        assert!(!is_aside("/fork and go on"));
        assert!(!is_aside("use /btw for that"));
    }
}
