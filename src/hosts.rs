//! The other machines: the settings' list of them, and opening a window on one.
//!
//! The registry is a file of this machine's (`ginka-core::hosts`), read and
//! written here directly because it says which daemon to ask and so cannot be
//! asked of one. What an entry says and how a window is named is
//! `ginka-ui::hosts`.

use anyhow::{Context as _, Result};
use ginka_client::{Discovery, SshHost};
use ginka_core::hosts::{Host, Hosts};
use ginka_core::{Paths, settings};
use ginka_ui::hosts::Check;
use ginka_ui::{Tokens, chrome};
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::InputState;
use gpui_component::{Sizable as _, h_flex, v_flex};
use std::collections::HashMap;

/// The machine registered as `name`, as the client is told about it.
pub fn find(home: &Paths, name: &str) -> Result<SshHost> {
    Ok(ssh(name, Hosts::load(home)?.get(name)?))
}

fn ssh(name: &str, host: &Host) -> SshHost {
    SshHost {
        name: name.to_string(),
        target: host.ssh.clone(),
        ginka: host.ginka.clone(),
    }
}

/// Where the window on `name` keeps its view state, ready to be used. The
/// first time, it takes after this machine's window.
pub fn view_state(home: &Paths, name: &str) -> Result<Paths> {
    let view = home.host_view(name);
    std::fs::create_dir_all(view.root())
        .with_context(|| format!("creating {}", view.root().display()))?;
    if !view.app_settings().exists() {
        let here: settings::AppSettings = settings::load(&home.app_settings());
        settings::save(&view.app_settings(), &here.for_another_machine())?;
    }
    Ok(view)
}

/// Open a window on `name`: this same program, started again for it.
pub fn open_window(name: &str) -> Result<()> {
    let program = std::env::current_exe().context("finding this program")?;
    let mut window = std::process::Command::new(program)
        .args(ginka_ui::hosts::window_arguments(name))
        .stdin(std::process::Stdio::null())
        .spawn()
        .context("opening another window")?;
    // It outlives this window; while this one is here, it collects it.
    std::thread::spawn(move || window.wait());
    Ok(())
}

/// The settings' list of machines and the form that adds one.
pub struct HostsView {
    home: Paths,
    /// The machine this window is for, when it is not this one.
    current: Option<String>,
    hosts: Hosts,
    checks: HashMap<String, Check>,
    name: Entity<InputState>,
    target: Entity<InputState>,
    ginka: Entity<InputState>,
    /// The machine armed for removal.
    removing: Option<String>,
    error: Option<String>,
}

impl HostsView {
    /// The machines registered under `home`.
    pub fn new(
        home: Paths,
        current: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = |key: &str, window: &mut Window, cx: &mut Context<Self>| {
            let placeholder = rust_i18n::t!(key).to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let mut view = Self {
            home,
            current,
            hosts: Hosts::default(),
            checks: HashMap::new(),
            name: field("settings.hosts.name", window, cx),
            target: field("settings.hosts.ssh", window, cx),
            ginka: field("settings.hosts.ginka", window, cx),
            removing: None,
            error: None,
        };
        view.reload(cx);
        view
    }

    /// Read the registry again: `ginka host` may have changed it.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        match Hosts::load(&self.home) {
            Ok(hosts) => {
                self.hosts = hosts;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    /// Every machine's name, in the order listed.
    pub fn names(&self) -> Vec<String> {
        self.hosts.hosts.keys().cloned().collect()
    }

    /// Change the registry as it now is on disk, and keep what was written.
    fn change(
        &mut self,
        change: impl FnOnce(&mut Hosts) -> Result<()>,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = Hosts::load(&self.home).and_then(|mut hosts| {
            change(&mut hosts)?;
            hosts.save(&self.home)?;
            Ok(hosts)
        });
        cx.notify();
        match changed {
            Ok(hosts) => {
                self.hosts = hosts;
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                false
            }
        }
    }

    /// Register what the form says, then ask whether it answers.
    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |field: &Entity<InputState>, cx: &App| field.read(cx).value().trim().to_string();
        let name = read(&self.name, cx);
        let target = read(&self.target, cx);
        let ginka = read(&self.ginka, cx);
        let mut host = Host::new(if target.is_empty() {
            name.clone()
        } else {
            target
        });
        if !ginka.is_empty() {
            host.ginka = ginka;
        }
        if self.change(|hosts| hosts.add(&name, host), cx) {
            for field in [&self.name, &self.target, &self.ginka] {
                field.update(cx, |field, cx| field.set_value("", window, cx));
            }
            self.check(name, cx);
        }
    }

    /// Forget a machine, on the second click: the first only arms it.
    fn remove(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.removing.as_deref() != Some(name) {
            self.removing = Some(name.to_string());
            cx.notify();
            return;
        }
        self.removing = None;
        self.change(
            |hosts| {
                hosts.remove(name);
                Ok(())
            },
            cx,
        );
    }

    /// Let agents here hand work to a machine, or stop letting them.
    fn toggle_agents(&mut self, name: &str, cx: &mut Context<Self>) {
        self.change(
            |hosts| {
                let mut host = hosts.get(name)?.clone();
                host.agents = !host.agents;
                hosts.add(name, host)
            },
            cx,
        );
    }

    /// Connect to a machine, and say what it has or why it did not answer.
    fn check(&mut self, name: String, cx: &mut Context<Self>) {
        let Ok(host) = self.hosts.get(&name).map(|host| ssh(&name, host)) else {
            return;
        };
        let handshake = self.home.daemon_handshake();
        self.checks.insert(name.clone(), Check::Asking);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    Discovery::new(handshake)
                        .on_host(Some(host))
                        .connect(None)
                        .await?
                        .machine()
                        .await
                })
                .await;
            this.update(cx, |this, cx| {
                let check = match answer {
                    Ok(machine) => Check::Reached(machine),
                    Err(error) => Check::Failed(format!("{error:#}")),
                };
                this.checks.insert(name, check);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open(&mut self, name: &str, cx: &mut Context<Self>) {
        self.error = open_window(name).err().map(|error| format!("{error:#}"));
        cx.notify();
    }

    fn row(&self, name: &str, host: &Host, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tokens = Tokens::global(cx).clone();
        let here = self.current.as_deref() == Some(name);
        let check = self.checks.get(name);
        let button = |action: &str, label: &str| {
            Button::new(SharedString::from(format!("host-{action}:{name}")))
                .ghost()
                .compact()
                .small()
                .label(rust_i18n::t!(label).to_string())
        };
        let owned = || name.to_string();
        h_flex()
            .w_full()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(tokens.colors().border_subtle)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .text_color(tokens.colors().text_primary)
                                    .child(name.to_string()),
                            )
                            .when(host.ssh != name, |this| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(host.ssh.clone()),
                                )
                            }),
                    )
                    .children(check.map(|check| {
                        div()
                            .text_xs()
                            .text_color(match check {
                                Check::Failed(_) => tokens.colors().status_error,
                                _ => tokens.colors().text_secondary,
                            })
                            .child(check.line())
                    })),
            )
            .child(
                chrome::segmented(cx).child(
                    chrome::segment(
                        SharedString::from(format!("host-agents:{name}")),
                        rust_i18n::t!("settings.hosts.agents").to_string(),
                        host.agents,
                        cx,
                    )
                    .on_click({
                        let name = owned();
                        cx.listener(move |this, _, _, cx| this.toggle_agents(&name, cx))
                    }),
                ),
            )
            .child(button("check", "settings.hosts.check").on_click({
                let name = owned();
                cx.listener(move |this, _, _, cx| this.check(name.clone(), cx))
            }))
            .child(if here {
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.hosts.here").to_string())
                    .into_any_element()
            } else {
                button("open", "settings.hosts.open")
                    .on_click({
                        let name = owned();
                        cx.listener(move |this, _, _, cx| this.open(&name, cx))
                    })
                    .into_any_element()
            })
            .child(
                button(
                    "remove",
                    if self.removing.as_deref() == Some(name) {
                        "settings.mcp_servers.remove_confirm"
                    } else {
                        "settings.mcp_servers.remove"
                    },
                )
                .on_click({
                    let name = owned();
                    cx.listener(move |this, _, _, cx| this.remove(&name, cx))
                }),
            )
    }
}

impl Render for HostsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::global(cx).clone();
        let rows: Vec<_> = self
            .hosts
            .hosts
            .iter()
            .map(|(name, host)| self.row(name, host, cx).into_any_element())
            .collect();
        v_flex()
            .id("hosts")
            .w_full()
            .py_2()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(tokens.colors().text_muted)
                    .child(rust_i18n::t!("settings.hosts.about").to_string()),
            )
            .children(rows)
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .gap_2()
                    .child(
                        div()
                            .w(px(150.))
                            .child(ginka_ui::field::input(&self.name).in_card()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .child(ginka_ui::field::input(&self.target).in_card()),
                    )
                    .child(
                        div()
                            .w(px(190.))
                            .child(ginka_ui::field::input(&self.ginka).in_card()),
                    )
                    .child(
                        Button::new("host-add")
                            .outline()
                            .compact()
                            .small()
                            .label(rust_i18n::t!("settings.mcp_servers.add").to_string())
                            .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                    ),
            )
            .children(self.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
    }
}
