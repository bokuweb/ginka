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

    pub(super) fn new_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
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

    /// Whether another page may be opened.
    pub(super) fn can_add_tab(&self) -> bool {
        self.tabs.len() + 1 < LIMIT
    }

    /// The pages open here, once there is more than one: the surface's own tab
    /// already names a page that is alone.
    pub(super) fn tab_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use ginka_ui::chrome;
        if self.tabs.is_empty() {
            return None;
        }
        let mut pages = self
            .views()
            .map(|(id, view)| (id, view.read(cx).title()))
            .collect::<Vec<_>>();
        pages.sort_unstable();
        let tabs = pages
            .into_iter()
            .map(|(id, title)| {
                let active = id == self.active;
                let title = match title.trim() {
                    "" | "about:blank" => rust_i18n::t!("surface.browser.tab.new").to_string(),
                    title => title.to_string(),
                };
                chrome::tab(("browser-tab", id as usize), active, cx)
                    .child(chrome::tab_label(title).max_w(px(140.)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.acting {
                            let _ = this.select(id, cx);
                        }
                    }))
                    .when(!active, |this| this.pr(px(8.)))
                    .when(active, |this| {
                        this.child(
                            chrome::tab_close(("browser-tab-close", id as usize), cx)
                                .tooltip(|window, cx| {
                                    gpui_component::tooltip::Tooltip::new(
                                        rust_i18n::t!("surface.browser.tab.close").to_string(),
                                    )
                                    .build(window, cx)
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    if !this.acting {
                                        let _ = this.close_tab(cx);
                                    }
                                })),
                        )
                    })
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        Some(
            h_flex()
                .id("browser-tabs")
                .w_full()
                .flex_shrink_0()
                .h(px(36.))
                .px_2()
                .gap_1()
                .items_center()
                .border_b_1()
                .border_color(Tokens::global(cx).colors().border_subtle)
                .overflow_x_scroll()
                .children(tabs)
                .children(self.can_add_tab().then(|| {
                    Button::new("browser-tab-new")
                        .compact()
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .tooltip(rust_i18n::t!("surface.browser.tab.new").to_string())
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !this.acting {
                                let _ = this.new_tab(window, cx);
                            }
                        }))
                }))
                .into_any_element(),
        )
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
