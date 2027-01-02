//! The `/` menu over the composer: everything a slash reaches, and what
//! choosing it does. What is in it is `ginka_ui::slash`'s to say.

use super::*;
use ginka_ui::slash::{self, Action, Item, Pick, Place};
use ginka_ui::surface::Surface;

/// The menu's rows, as the last `/` typed asked for them.
#[derive(Default)]
pub(super) struct SlashMenu {
    /// Everything there is from here, kept after the menu closes so a command
    /// sent whole is still known for what it is.
    all: Vec<Item>,
    /// What the query leaves of it, in the order shown.
    pub(super) shown: Vec<Item>,
    query: String,
}

impl SlashMenu {
    fn narrow(&mut self, query: &str) {
        self.query = query.to_string();
        self.shown = slash::matching(&self.all, query);
    }

    /// Where row `at` is among the menu's children, headings included.
    pub(super) fn child_index(&self, at: usize) -> usize {
        slash::child_index(&self.shown, at, &self.query)
    }
}

impl Shell {
    fn slash_place(&self) -> Place {
        let conversation = !self.starting_new_session();
        Place {
            workspace: self.session.is_some(),
            conversation,
            effort: self
                .selected_model()
                .is_some_and(|model| !model.reasoning_efforts.is_empty()),
            permissions: self.shown_access().is_some(),
            undo: conversation && self.undoable_turn().is_some(),
        }
    }

    /// The checkpoint of the newest turn on screen, when it can be undone.
    fn undoable_turn(&self) -> Option<ginka_protocol::CheckpointId> {
        let session = self.session.as_ref()?.session.as_ref()?;
        self.checkpoints
            .iter()
            .filter(|point| &point.session == session)
            .max_by_key(|point| point.turn)
            .filter(|point| point.can_undo)
            .map(|point| point.id.clone())
    }

    /// The workspace whose command files are offered: the one on screen, or
    /// the one the first message of a new chat will go to.
    fn slash_workspace(&self, cx: &App) -> Option<WorkspaceId> {
        if let Some(row) = &self.session {
            return Some(row.workspace.clone());
        }
        let name = self.target_project.as_ref()?;
        let project = self.projects.iter().find(|project| &project.name == name)?;
        workspace_for_new_chat(self.sidebar.read(cx).rows(), project)
    }

    /// Offer what the `/` being typed may mean. Answers whether one is being
    /// typed.
    ///
    /// The daemon is asked once, when the menu opens; what is typed after that
    /// narrows the answer here.
    pub(super) fn offer_commands(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(query) = ginka_ui::transcript::command_being_typed(text) else {
            if self.picker == Some(Picker::Command) {
                self.picker = None;
            }
            return false;
        };
        if self.picker == Some(Picker::Command) {
            self.show_commands(query);
            return true;
        }
        let workspace = self.slash_workspace(cx);
        let session = self
            .session
            .as_ref()
            .and_then(|row| row.session.clone())
            .filter(|_| !self.starting_new_session());
        let project = self.target_project.clone();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let asked = (workspace.clone(), session.clone());
            let (commands, skills) = cx
                .background_spawn(async move {
                    let commands = match &workspace {
                        Some(workspace) => link.commands(workspace, session).await,
                        None => ginka_core::commands::built_in(),
                    };
                    let skills = link.callable_skills(workspace, project, "").await;
                    (commands, skills)
                })
                .await;
            this.update(cx, |this, cx| {
                let now = this.slash_workspace(cx);
                let conversation = this
                    .session
                    .as_ref()
                    .and_then(|row| row.session.clone())
                    .filter(|_| !this.starting_new_session());
                if (now, conversation) != asked {
                    return;
                }
                this.slash.all = slash::items(&commands, &skills, this.slash_place());
                let text = this.composer.read(cx).value().to_string();
                if let Some(query) = ginka_ui::transcript::command_being_typed(&text) {
                    this.show_commands(query);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        true
    }

    /// Show what `query` leaves of the menu, or no menu when that is nothing.
    fn show_commands(&mut self, query: &str) {
        self.slash.narrow(query);
        self.picker = (!self.slash.shown.is_empty()).then_some(Picker::Command);
        self.highlight(0);
    }

    /// Forget what could be reached from where the window was.
    pub(super) fn forget_commands(&mut self) {
        self.slash = SlashMenu::default();
    }

    /// Return on the highlighted command. One typed in full is sent as it is,
    /// unless it has to be told more.
    pub(super) fn take_command(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.slash.shown.get(at).cloned() else {
            return;
        };
        let whole = self.composer.read(cx).value().trim() == item.typed;
        match &item.pick {
            Pick::Insert(name) if whole && !item.needs_more => {
                self.choose_command(Pick::Send(name.clone()), window, cx)
            }
            _ => self.choose_command(item.pick, window, cx),
        }
    }

    /// Do what a row of the menu stands for.
    fn choose_command(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = None;
        match pick {
            Pick::Insert(name) => self.fill_composer(format!("/{name} "), window, cx),
            Pick::Skill(name) => self.fill_composer(format!("${name} "), window, cx),
            Pick::Send(name) => {
                self.fill_composer(format!("/{name}"), window, cx);
                self.submit(window, cx);
            }
            Pick::Do(action) => {
                self.fill_composer(String::new(), window, cx);
                // At once: some of them leave this workspace, whose draft the
                // command would otherwise stay.
                self.save_composer_draft(String::new(), cx);
                self.run_slash_action(action, window, cx);
            }
        }
        cx.notify();
    }

    /// Carry out `draft` when it is a command of the window's own, sent with
    /// the menu put away. Answers whether it was one.
    pub(super) fn sends_action(
        &mut self,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let action = slash::action_named(draft, &self.slash.all);
        if let Some(action) = action {
            self.choose_command(Pick::Do(action), window, cx);
        }
        action.is_some()
    }

    fn run_slash_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        use ginka_ui::palette::{Command, RowAction};
        let command = match action {
            Action::Attach => Command::AttachFiles,
            Action::Rename => Command::Row(RowAction::Rename),
            Action::Find => Command::FindTranscript,
            Action::Resume => Command::ResumeFromCli,
            Action::Search => Command::SearchEverywhere,
            Action::Diff => Command::ShowSurface(Surface::Git),
            Action::Files => Command::ShowSurface(Surface::Files),
            Action::Browser => Command::ShowSurface(Surface::Browser),
            Action::Usage => Command::ShowSurface(Surface::Reports),
            Action::Skills => Command::ShowSurface(Surface::Skills),
            Action::New => return self.on_new_tab(&NewTab, window, cx),
            Action::Settings => return self.on_open_settings(&OpenSettings, window, cx),
            Action::Model => return self.open_model_picker(window, cx),
            Action::Effort => return self.toggle_model_controls(window, cx),
            Action::Agent => return self.toggle_picker(Picker::Agent, cx),
            Action::Permissions => return self.toggle_picker(Picker::Access, cx),
            Action::Undo => {
                if let Some(checkpoint) = self.undoable_turn() {
                    self.undo_turn(checkpoint, cx);
                }
                return;
            }
            Action::Terminal => {
                self.bring_terminals_on_screen(cx);
                return;
            }
        };
        self.run_command(command, None, window, cx);
    }

    /// The menu, as wide as the composer it belongs to.
    pub(super) fn slash_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.slash.shown.is_empty() {
            return None;
        }
        let tokens = Tokens::global(cx).clone();
        let mut children = Vec::with_capacity(self.slash.shown.len() + 7);
        for (at, item) in self.slash.shown.iter().enumerate() {
            if slash::heads(&self.slash.shown, at, &self.slash.query) {
                children.push(
                    div()
                        .flex_shrink_0()
                        .px(px(9.))
                        .pt(px(if at == 0 { 4. } else { 10. }))
                        .pb(px(4.))
                        .text_size(px(11.))
                        .text_color(tokens.colors().text_muted)
                        .child(item.group.title())
                        .into_any_element(),
                );
            }
            children.push(self.slash_row(at, item, &tokens, cx));
        }
        Some(
            v_flex()
                .id("slash-menu")
                .w(px((f32::from(self.composer_width) - 32.).max(320.)))
                .max_h(px(360.))
                .p_1()
                .rounded(px(tokens.radius.surface))
                .bg(tokens.colors().menu_gradient())
                .shadow(tokens.colors().float_shadow())
                .border_1()
                .border_color(tokens.colors().border_strong)
                .overflow_y_scroll()
                .track_scroll(&self.picker_scroll)
                .children(children)
                .into_any_element(),
        )
    }

    fn slash_row(
        &self,
        at: usize,
        item: &Item,
        tokens: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon = match item.icon {
            Some(path) => Icon::empty().path(path),
            None => self
                .session
                .as_ref()
                .map(|row| row.agent.logo())
                .unwrap_or_else(|| Icon::empty().path(ginka_ui::assets::icon::AGENT_OTHER)),
        };
        let pick = item.pick.clone();
        h_flex()
            .id(SharedString::from(format!("command:{}", item.typed)))
            .w_full()
            .flex_shrink_0()
            .role(gpui::Role::Button)
            .aria_label(item.title.clone())
            .h(px(32.))
            .px(px(9.))
            .gap(px(9.))
            .items_center()
            .rounded(px(tokens.radius.control))
            .cursor_pointer()
            .when(at == self.picker_at, |this| {
                this.bg(tokens.colors().row_active())
            })
            .hover(|this| this.bg(tokens.colors().row_hover()))
            .on_click(
                cx.listener(move |this, _, window, cx| {
                    this.choose_command(pick.clone(), window, cx)
                }),
            )
            .child(
                icon.size_4()
                    .flex_shrink_0()
                    .text_color(tokens.colors().text_secondary),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_size(px(13.))
                    .text_color(tokens.colors().text_primary)
                    .child(item.title.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(tokens.colors().text_muted)
                    .child(item.note.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.3))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(tokens.colors().text_muted)
                    .child(item.typed.clone()),
            )
            .into_any_element()
    }
}
