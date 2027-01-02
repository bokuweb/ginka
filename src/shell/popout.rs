//! A workspace in a window of its own, and back (`ginka_ui::popout`).
//!
//! Both windows are this program's, each with its own [`Shell`] and its own
//! connection to the daemon. Whatever one does to the other waits until its
//! own update is over: a shell cannot be changed while it is changing another.

use super::*;
use ginka_core::settings::WorkspaceLayoutSettings;
use ginka_ui::popout::{self, Holds};

/// A window of its own, as the main window knows it.
pub(super) struct Popout {
    workspace: WorkspaceId,
    window: AnyWindowHandle,
    shell: WeakEntity<Shell>,
}

/// The way back, in a window of its own.
pub(super) struct Home {
    workspace: WorkspaceId,
    /// This window.
    own: AnyWindowHandle,
    main: WeakEntity<Shell>,
    main_window: AnyWindowHandle,
    /// What the window is called now, for a task switcher.
    titled: SharedString,
}

/// What was to be shown once a workspace is on screen.
struct Pending {
    conversation: Option<SessionId>,
    /// The entry of `conversation` to scroll to.
    entry: Option<u64>,
    file: Option<String>,
    query: Option<String>,
}

impl Shell {
    /// Whether this is a conversation's own window rather than the main one.
    pub(super) fn is_popout(&self) -> bool {
        self.home.is_some()
    }

    /// Whether the reader has any of the app's windows in front.
    pub(super) fn is_watched(&self, cx: &App) -> bool {
        self.window_active
            || self.popouts.iter().any(|popout| {
                popout
                    .shell
                    .upgrade()
                    .is_some_and(|shell| shell.read(cx).window_active)
            })
    }

    /// Give `workspace` a window of its own, or bring forward the one it has.
    pub(super) fn pop_out(
        &mut self,
        workspace: &WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_popout() || !self.sidebar.read(cx).holds().here(workspace) {
            return self.show_elsewhere(workspace, cx);
        }
        let rows = self.sidebar.read(cx).rows().to_vec();
        if !rows.iter().any(|row| &row.workspace == workspace) {
            return;
        }
        let on_screen = self.session.as_ref().map(|row| &row.workspace) == Some(workspace);
        let conversation = on_screen.then(|| self.shown_session().cloned()).flatten();
        if on_screen {
            self.remember_workspace_view(cx);
        }
        let mut settings = self.settings.clone();
        settings.sidebar_open = false;

        // This window lets go of it first: its terminals and its draft are
        // the other one's from here on.
        self.set_taken(workspace, true, cx);
        self.tabs.retain_workspaces(|open| open != workspace);
        if on_screen {
            let next = self.tabs.active().cloned();
            self.show_tab(next, window, cx);
        } else {
            self.persist_tabs();
        }

        let places = self.places.clone();
        let bounds = popout::place(window.bounds(), self.popouts.len());
        let main_window = window.window_handle();
        let workspace = workspace.clone();
        cx.spawn(async move |this, cx| {
            let mut shell = None;
            let opened = cx.update(|cx| {
                crate::window::open(bounds, popout::MIN_WIDTH, cx, |window, cx| {
                    let own = cx.new(|cx| Shell::new(places, settings, window, cx));
                    own.update(cx, |own, cx| {
                        own.hold_only(
                            Home {
                                workspace: workspace.clone(),
                                own: window.window_handle(),
                                main: this.clone(),
                                main_window,
                                titled: SharedString::default(),
                            },
                            rows,
                            conversation,
                            cx,
                        )
                    });
                    shell = Some(own.downgrade());
                    own
                })
            });
            this.update(cx, |this, cx| match (opened, shell) {
                (Ok(window), Some(shell)) => this.popouts.push(Popout {
                    workspace,
                    window,
                    shell,
                }),
                (opened, _) => {
                    this.set_taken(&workspace, false, cx);
                    if let Err(error) = opened {
                        this.show_notice(format!("{error:#}"), cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Make this new window `home.workspace`'s own.
    fn hold_only(
        &mut self,
        home: Home,
        rows: Vec<SessionRow>,
        conversation: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let workspace = home.workspace.clone();
        self.home = Some(home);
        // It opens on its workspace, not where the main window was left.
        self.selection_restored = true;
        self.pending_conversation = conversation.map(|session| (workspace.clone(), session));
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_holds(Holds::Only(workspace.clone()), cx);
            sidebar.set_rows(rows, cx);
            sidebar.select_workspace(&workspace, cx);
        });
        cx.on_release(|this, cx| {
            this.remember_workspace_view(cx);
            let Some(home) = this.home.take() else { return };
            let layout = this.settings.workspace_layouts.remove(&home.workspace.0);
            home.main
                .update(cx, |main, cx| main.take_back(&home.workspace, layout, cx))
                .ok();
        })
        .detach();
    }

    /// `workspace` is this window's again, arranged as its own one left it.
    fn take_back(
        &mut self,
        workspace: &WorkspaceId,
        layout: Option<WorkspaceLayoutSettings>,
        cx: &mut Context<Self>,
    ) {
        let open = self.popouts.len();
        self.popouts.retain(|popout| &popout.workspace != workspace);
        if self.popouts.len() == open {
            return;
        }
        self.set_taken(workspace, false, cx);
        if let Some(layout) = layout {
            self.settings
                .workspace_layouts
                .insert(workspace.0.clone(), layout);
            self.save_settings();
        }
    }

    fn set_taken(&self, workspace: &WorkspaceId, out: bool, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| {
            let mut holds = sidebar.holds().clone();
            holds.set_taken(workspace, out);
            sidebar.set_holds(holds, cx);
        });
    }

    /// Close this window and show its conversation in the main one.
    pub(super) fn return_to_main(&mut self, cx: &mut Context<Self>) {
        self.remember_workspace_view(cx);
        let Some(home) = &self.home else { return };
        let (own, workspace) = (home.own, home.workspace.clone());
        let layout = self.settings.workspace_layouts.get(&workspace.0).cloned();
        let conversation = self.shown_session().cloned();
        self.in_main_window(true, cx, move |main, window, cx| {
            main.take_back(&workspace, layout, cx);
            let pending = Pending {
                conversation,
                entry: None,
                file: None,
                query: None,
            };
            main.show_here(&workspace, pending, window, cx);
        });
        close(own, cx);
    }

    /// Close this window: its workspace is gone or put away.
    pub(super) fn close_if_gone(&self, cx: &mut Context<Self>) {
        let Some(home) = &self.home else { return };
        let gone = match self.sidebar.read(cx).selected_row() {
            Some(row) => row.archived,
            None => self.sidebar.read(cx).selection().is_none(),
        };
        if gone {
            close(home.own, cx);
        }
    }

    /// Close every window this one gave a workspace to. They have nowhere to
    /// go back to without it.
    pub(super) fn close_popouts(&mut self, cx: &mut App) {
        for popout in self.popouts.drain(..) {
            close(popout.window, cx);
        }
    }

    /// Take `workspace` back at once, for a prompt sent into it from here.
    pub(super) fn reclaim(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
        if let Some(popout) = self
            .popouts
            .iter()
            .find(|popout| &popout.workspace == workspace)
        {
            close(popout.window, cx);
            self.take_back(workspace, None, cx);
        }
    }

    /// Show `workspace` in the window that holds it, with whatever was about
    /// to be shown of it here.
    pub(super) fn show_elsewhere(&mut self, workspace: &WorkspaceId, cx: &mut Context<Self>) {
        let conversation = taken_for(&mut self.pending_conversation, workspace);
        let entry = self
            .pending_entry
            .take_if(|(of, _)| conversation.as_ref() == Some(of))
            .map(|(_, entry)| entry);
        let pending = Pending {
            conversation,
            entry,
            file: taken_for(&mut self.pending_file_open, workspace),
            query: taken_for(&mut self.pending_transcript_query, workspace),
        };
        let of = workspace.clone();
        let show = move |there: &mut Shell, window: &mut Window, cx: &mut Context<Shell>| {
            there.show_here(&of, pending, window, cx)
        };
        if self.is_popout() {
            self.in_main_window(true, cx, show);
        } else {
            self.in_popout(workspace, cx, show);
        }
    }

    fn show_here(
        &mut self,
        workspace: &WorkspaceId,
        pending: Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_screen = self.session.as_ref().map(|row| &row.workspace) == Some(workspace)
            && self.sidebar.read(cx).place() == crate::sidebar::Place::Workspace;
        let of = |value| (workspace.clone(), value);
        if let Some(session) = pending.conversation {
            self.pending_entry = pending.entry.map(|entry| (session.clone(), entry));
            self.pending_conversation = Some((workspace.clone(), session));
        }
        if !on_screen {
            // Taken up by what selecting it sets off.
            self.pending_file_open = pending.file.map(of);
            self.pending_transcript_query = pending.query.map(of);
            return self
                .sidebar
                .update(cx, |sidebar, cx| sidebar.select_workspace(workspace, cx));
        }
        self.show_pending_conversation(cx);
        self.show_pending_entry(cx);
        if let Some(path) = pending.file {
            let workspace = workspace.clone();
            let place = ginka_ui::editor::FilePlace { workspace, path };
            self.open_file_in(place, false, window, cx);
        }
        if let Some(query) = pending.query {
            self.find_in_conversation(query, window, cx);
        }
        cx.notify();
    }

    /// Let the window that has `workspace` open a `ginka://` link into it.
    /// Answers whether one has.
    pub(super) fn link_to_popout(
        &self,
        workspace: &WorkspaceId,
        link: String,
        cx: &mut Context<Self>,
    ) -> bool {
        self.in_popout(workspace, cx, move |there, window, cx| {
            there.open_link(link, window, cx)
        })
    }

    /// Do `act` in the main window, brought forward if `forward`. Answers
    /// `false`, having done nothing, when this is the main window.
    pub(super) fn in_main_window(
        &self,
        forward: bool,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    ) -> bool {
        let Some(home) = &self.home else {
            return false;
        };
        in_window(home.main_window, home.main.clone(), forward, cx, act);
        true
    }

    fn in_popout(
        &self,
        workspace: &WorkspaceId,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
    ) -> bool {
        let Some(popout) = self
            .popouts
            .iter()
            .find(|popout| &popout.workspace == workspace)
        else {
            return false;
        };
        in_window(popout.window, popout.shell.clone(), true, cx, act);
        true
    }

    /// Change a preference here and in every other window. The main window
    /// keeps the file.
    pub(super) fn change_settings(
        &mut self,
        change: impl Fn(&mut AppSettings) + Clone + 'static,
        cx: &mut Context<Self>,
    ) {
        change(&mut self.settings);
        self.work_stale = true;
        cx.notify();
        let wider = change.clone();
        if self.in_main_window(false, cx, move |main, _, cx| {
            main.change_settings(wider, cx)
        }) {
            return;
        }
        self.save_settings();
        for popout in &self.popouts {
            let change = change.clone();
            in_window(
                popout.window,
                popout.shell.clone(),
                false,
                cx,
                move |there, _, cx| {
                    change(&mut there.settings);
                    there.work_stale = true;
                    cx.notify();
                },
            );
        }
    }

    /// Call this window what its conversation is called.
    pub(super) fn sync_window_title(&mut self, window: &mut Window) {
        let (Some(home), Some(row)) = (&mut self.home, &self.session) else {
            return;
        };
        if home.titled != row.title {
            home.titled = row.title.clone();
            window.set_window_title(&format!("{} — Ginka", row.title));
        }
    }

    /// The way back to the main window, in the header of a window of its own.
    pub(super) fn return_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.is_popout().then(|| {
            Button::new("return-to-main")
                .ghost()
                .compact()
                .tooltip(rust_i18n::t!("palette.popout.back").to_string())
                .child(Icon::new(IconName::Minimize).size_4())
                .on_click(cx.listener(|this, _, _, cx| this.return_to_main(cx)))
        })
    }

    pub(super) fn on_pop_out(&mut self, _: &PopOut, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_popout() {
            return self.return_to_main(cx);
        }
        if let Some(workspace) = self.session.as_ref().map(|row| row.workspace.clone()) {
            self.pop_out(&workspace, window, cx);
        }
    }
}

/// What `slot` holds for `workspace`, taken out of it.
fn taken_for<T>(slot: &mut Option<(WorkspaceId, T)>, workspace: &WorkspaceId) -> Option<T> {
    slot.take_if(|(of, _)| of == workspace)
        .map(|(_, value)| value)
}

fn in_window(
    window: AnyWindowHandle,
    shell: WeakEntity<Shell>,
    forward: bool,
    cx: &mut App,
    act: impl FnOnce(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
) {
    cx.defer(move |cx| {
        window
            .update(cx, |_, window, cx| {
                if forward {
                    window.activate_window();
                }
                shell.update(cx, |shell, cx| act(shell, window, cx)).ok();
            })
            .ok();
    });
}

fn close(window: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        window
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    });
}
