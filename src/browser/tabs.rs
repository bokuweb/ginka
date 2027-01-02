//! Tabs belong to one pane. Only the foreground view may answer an agent.
use super::*;

pub(super) const LIMIT: usize = 8;

impl BrowserPane {
    pub(super) fn watch(view: &Entity<Webview>, cx: &mut Context<Self>) {
        cx.subscribe(view, |this, source, event: &WebviewEvent, cx| {
            if source != this.webview {
                return;
            }
            let WebviewEvent::Message(body) = event;
            this.receive(body, cx);
        })
        .detach();
        cx.observe(view, |this, source, cx| {
            if source != this.webview {
                return;
            }
            #[cfg(target_os = "macos")]
            if this.recorder.changed_site(&source.read(cx).url()) {
                this.stop_recording(cx);
            }
            this.refresh_tools(cx);
            let loading = source.read(cx).is_loading();
            if this.loading && !loading {
                this.page_loaded(&source, cx);
            }
            this.loading = loading;
            cx.notify();
        })
        .detach();
    }

    fn views(&self) -> impl Iterator<Item = (u32, &Entity<Webview>)> {
        self.tabs
            .iter()
            .map(|(id, view)| (*id, view))
            .chain([(self.active, &self.webview)])
    }

    pub(super) fn list(&self, cx: &App) -> BrowserPage {
        let mut rows = self
            .views()
            .map(|(id, view)| {
                let url = view.read(cx).url();
                let location = origin(&url)
                    .filter(|key| self.grants.contains(key))
                    .unwrap_or_else(|| "unapproved".into());
                serde_json::json!({"tab":id,"active":id==self.active,"origin":location})
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| row["tab"].as_u64());
        BrowserPage {
            value: Some(serde_json::Value::Array(rows).to_string()),
            ..Default::default()
        }
    }

    fn select(&mut self, id: u32, cx: &mut Context<Self>) -> Result<(), String> {
        if id == self.active {
            return Ok(());
        }
        let view = self.tabs.remove(&id).ok_or("no such tab")?;
        #[cfg(target_os = "macos")]
        self.stop_recording(cx);
        #[cfg(target_os = "windows")]
        {
            self.webview.read(cx).set_visible(false);
            view.read(cx).set_visible(self.visible);
        }
        self.tabs
            .insert(self.active, std::mem::replace(&mut self.webview, view));
        self.active = id;
        self.loading = self.webview.read(cx).is_loading();
        self.typing = false;
        self.shown_url.clear();
        self.suggestions.clear();
        self.inspecting = false;
        self.finding = None;
        self.reply = None;
        self.complaint = None;
        #[cfg(target_os = "macos")]
        {
            self.tools = None;
        }
        if !self.loading {
            self.webview.read(cx).eval(&inspect_script());
        }
        self.refresh_tools(cx);
        cx.notify();
        Ok(())
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if self.tabs.len() + 1 >= LIMIT {
            return Err("close a tab first (limit 8)".into());
        }
        #[cfg(target_os = "macos")]
        let view = cx.new(|cx| {
            Webview::new_in_context(
                window,
                cx,
                WebviewOptions::url("about:blank"),
                Some(self.profile.clone()),
            )
        });
        #[cfg(target_os = "windows")]
        let view = cx.new(|cx| Webview::new(window, cx, WebviewOptions::url("about:blank")));
        Self::watch(&view, cx);
        self.last_tab += 1;
        self.tabs.insert(self.last_tab, view);
        self.select(self.last_tab, cx)
    }

    fn close_tab(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let id = *self
            .tabs
            .keys()
            .next_back()
            .ok_or("cannot close the last tab")?;
        let old = self.active;
        self.select(id, cx)?;
        self.tabs.remove(&old);
        Ok(())
    }

    pub(super) fn tab_bar(&self, cx: &mut Context<Self>) -> Div {
        let mut ids = self.views().map(|(id, _)| id).collect::<Vec<_>>();
        ids.sort_unstable();
        let mut row = strip(cx).gap_1();
        for id in ids {
            let title = if id == self.active {
                &self.webview
            } else {
                &self.tabs[&id]
            }
            .read(cx)
            .title();
            row = row.child(
                Button::new(("browser-tab", id as usize))
                    .compact()
                    .when(id != self.active, |b| b.ghost())
                    .label(id.to_string())
                    .tooltip(title)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.acting {
                            let _ = this.select(id, cx);
                        }
                    })),
            );
        }
        if self.tabs.len() + 1 < LIMIT {
            row = row.child(
                Button::new("browser-tab-new")
                    .compact()
                    .ghost()
                    .icon(IconName::Plus)
                    .tooltip(rust_i18n::t!("surface.browser.tab.new").to_string())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.acting {
                            let _ = this.new_tab(window, cx);
                        }
                    })),
            );
        }
        if !self.tabs.is_empty() {
            row = row.child(
                Button::new("browser-tab-close")
                    .compact()
                    .ghost()
                    .icon(IconName::Close)
                    .tooltip(rust_i18n::t!("surface.browser.tab.close").to_string())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.acting {
                            let _ = this.close_tab(cx);
                        }
                    })),
            );
        }
        let row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(self.webview.read(cx).title()),
        );
        #[cfg(target_os = "macos")]
        let row = {
            use gpui_component::Disableable as _;
            let page = self.webview.read(cx);
            row.child(
                Button::new("browser-record")
                    .compact()
                    .ghost()
                    .label(rust_i18n::t!("surface.browser.record").to_string())
                    .disabled(
                        !self.recorder.idle()
                            || self.acting
                            || self.loading
                            || origin(&page.url()).is_none(),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let _ = this.request_recording(cx);
                    })),
            )
            .child(
                Button::new("browser-annotate")
                    .compact()
                    .ghost()
                    .label(rust_i18n::t!("surface.browser.annotate").to_string())
                    .tooltip(rust_i18n::t!("surface.browser.annotate_tip").to_string())
                    .disabled(self.acting || self.loading || origin(&page.url()).is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.annotate(cx))),
            )
        };
        row
    }
}

pub(super) fn change(
    pane: &WeakEntity<BrowserPane>,
    action: &BrowserAction,
    cx: &mut AsyncApp,
) -> Result<BrowserPage, String> {
    let handle = pane.update(cx, |this, _| this.window).map_err(gone)?;
    handle
        .update(cx, |_, window, cx| {
            pane.update(cx, |this, cx| {
                match action {
                    BrowserAction::NewTab { url } => {
                        let url = ginka_ui::browser::agent_address(url)?;
                        this.new_tab(window, cx)?;
                        this.navigate(&url, cx);
                    }
                    BrowserAction::SwitchTab { tab } => this.select(*tab, cx)?,
                    BrowserAction::CloseTab => this.close_tab(cx)?,
                    _ => {}
                }
                Ok(this.list(cx))
            })
        })
        .map_err(gone)?
        .map_err(gone)?
}
