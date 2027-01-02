//! The settings' list of the agents the public ACP registry has: finding one,
//! installing it, and taking it out again.
//!
//! The daemon reads the registry and installs (`ginka-core::acp_registry`).
//! It is asked only once the reader asks, because that goes to the network.

use crate::daemon::DaemonLink;
use ginka_protocol::model::{RegistryAgent, RegistrySource};
use ginka_protocol::rpc::{Request, Response};
use ginka_ui::Tokens;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Asks the window to open an agent's sign-in, which takes a terminal.
pub struct SignIn(pub String);

/// The registry's agents, as last read.
pub struct RegistryView {
    link: Arc<DaemonLink>,
    /// `None` until it has been asked for.
    agents: Option<Vec<RegistryAgent>>,
    loading: bool,
    error: Option<String>,
    query: Entity<InputState>,
    /// The agents being installed or removed.
    busy: HashSet<String>,
    /// What went wrong with one.
    failures: HashMap<String, String>,
    /// The agent armed for removal.
    removing: Option<String>,
    _typing: Subscription,
}

impl EventEmitter<SignIn> for RegistryView {}

impl RegistryView {
    /// A list that has not been read yet.
    pub fn new(link: Arc<DaemonLink>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = rust_i18n::t!("settings.registry.search").to_string();
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let typing = cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            link,
            agents: None,
            loading: false,
            error: None,
            query,
            busy: HashSet::new(),
            failures: HashMap::new(),
            removing: None,
            _typing: typing,
        }
    }

    /// Ask the daemon for the list.
    fn load(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { link.ask_result(Request::ListRegistryAgents).await })
                .await;
            this.update(cx, |this, cx| {
                this.loading = false;
                match answer {
                    Ok(Response::RegistryAgents { agents, error }) => {
                        this.agents = Some(agents);
                        this.error = error;
                    }
                    Ok(other) => this.error = Some(format!("unexpected answer: {other:?}")),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Have the daemon install or remove `id`, which leaves `installed` of it.
    fn change(
        &mut self,
        id: String,
        request: Request,
        installed: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.failures.remove(&id);
        cx.notify();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move { link.ask_result(request).await })
                .await;
            this.update(cx, |this, cx| {
                this.busy.remove(&id);
                match answer {
                    Ok(_) => {
                        let listed = this.agents.iter_mut().flatten();
                        for agent in listed.filter(|agent| agent.id == id) {
                            agent.installed = installed.clone();
                        }
                    }
                    Err(error) => {
                        this.failures.insert(id, error);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Take an agent out, on the second click: the first only arms it.
    fn remove(&mut self, id: String, cx: &mut Context<Self>) {
        if self.removing.as_ref() != Some(&id) {
            self.removing = Some(id);
            cx.notify();
            return;
        }
        self.removing = None;
        self.change(id.clone(), Request::RemoveRegistryAgent { id }, None, cx);
    }

    /// What is to know before installing it: where it comes from, under which
    /// license, and that a download cannot be checked when it cannot.
    fn about(agent: &RegistryAgent) -> String {
        let source = agent.source.map(|source| {
            rust_i18n::t!(match source {
                RegistrySource::Download => "settings.registry.download",
                RegistrySource::Npm => "settings.registry.npm",
                RegistrySource::PyPi => "settings.registry.pypi",
            })
            .to_string()
        });
        let unchecked = (agent.source.is_some() && !agent.checksum)
            .then(|| rust_i18n::t!("settings.registry.unchecked").to_string());
        let parts: Vec<String> = [
            Some(agent.version.clone()),
            source,
            agent.license.clone(),
            unchecked,
        ]
        .into_iter()
        .flatten()
        .collect();
        parts.join(" · ")
    }

    /// What can be done with an agent, or why nothing can.
    fn actions(&self, agent: &RegistryAgent, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let note = |text: String| {
            div()
                .flex_none()
                .text_xs()
                .text_color(tokens.colors().text_muted)
                .child(text)
                .into_any_element()
        };
        if let Some(driver) = &agent.covered_by {
            let name = ginka_ui::workspace::Agent::name_of(driver).to_string();
            return note(rust_i18n::t!("settings.registry.covered", agent = name).to_string());
        }
        if agent.source.is_none() && agent.installed.is_none() {
            return note(rust_i18n::t!("settings.registry.not_here").to_string());
        }
        let busy = self.busy.contains(&agent.id);
        let button = |action: &str, label: &str| {
            Button::new(SharedString::from(format!(
                "registry-{action}:{}",
                agent.id
            )))
            .compact()
            .small()
            .disabled(busy)
            .label(rust_i18n::t!(label).to_string())
        };
        let id = || agent.id.clone();
        let install = (agent.installed.is_none() || agent.update_available()).then(|| {
            let (id, version) = (id(), agent.version.clone());
            button(
                "install",
                match (busy, agent.installed.is_some()) {
                    (true, _) => "settings.registry.busy",
                    (false, true) => "settings.registry.update",
                    (false, false) => "settings.registry.install",
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let request = Request::InstallRegistryAgent { id: id.clone() };
                this.change(id.clone(), request, Some(version.clone()), cx);
            }))
        });
        h_flex()
            .flex_none()
            .gap_1()
            .when(agent.installed.is_some(), |this| {
                let (login, remove) = (id(), id());
                this.child(
                    button("login", "settings.logins.sign_in")
                        .ghost()
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(SignIn(login.clone())))),
                )
                .child(
                    button(
                        "remove",
                        if self.removing.as_ref() == Some(&agent.id) {
                            "settings.mcp_servers.remove_confirm"
                        } else {
                            "settings.mcp_servers.remove"
                        },
                    )
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(remove.clone(), cx))),
                )
            })
            .children(install)
            .into_any_element()
    }

    fn row(&self, agent: &RegistryAgent, cx: &mut Context<Self>) -> AnyElement {
        let tokens = Tokens::global(cx).clone();
        let colors = tokens.colors();
        let line = |text: String, color| {
            div()
                .w_full()
                .truncate()
                .text_xs()
                .text_color(color)
                .child(text)
        };
        h_flex()
            .w_full()
            .py_2()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(colors.border_subtle)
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
                                    .text_color(colors.text_primary)
                                    .child(agent.name.clone()),
                            )
                            .children(agent.installed.as_ref().map(|version| {
                                let says = if *version == agent.version {
                                    rust_i18n::t!("settings.registry.current")
                                } else {
                                    rust_i18n::t!(
                                        "settings.registry.installed",
                                        version = version.clone()
                                    )
                                };
                                div()
                                    .text_xs()
                                    .text_color(colors.text_secondary)
                                    .child(says.to_string())
                            })),
                    )
                    .when(!agent.description.is_empty(), |this| {
                        this.child(line(agent.description.clone(), colors.text_secondary))
                    })
                    .child(line(Self::about(agent), colors.text_muted))
                    .children(self.failures.get(&agent.id).map(|error| {
                        div()
                            .text_xs()
                            .text_color(colors.status_error)
                            .child(error.clone())
                    })),
            )
            .child(self.actions(agent, cx))
            .into_any_element()
    }
}

impl Render for RegistryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::global(cx).clone();
        let query = self.query.read(cx).value().to_string();
        // What is installed first: that is what the reader comes back to.
        let mut shown: Vec<RegistryAgent> = self
            .agents
            .iter()
            .flatten()
            .filter(|agent| agent.matches(&query))
            .cloned()
            .collect();
        shown.sort_by_key(|agent| agent.installed.is_none());
        let rows: Vec<AnyElement> = shown.iter().map(|agent| self.row(agent, cx)).collect();
        let muted = |text: String| {
            div()
                .text_xs()
                .text_color(tokens.colors().text_muted)
                .child(text)
        };
        v_flex()
            .id("acp-registry")
            .w_full()
            .py_2()
            .gap_2()
            .child(muted(rust_i18n::t!("settings.registry.about").to_string()))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .when(self.agents.is_some(), |this| {
                        this.child(
                            div()
                                .flex_1()
                                .child(ginka_ui::field::input(&self.query).in_card()),
                        )
                    })
                    .child(
                        Button::new("registry-load")
                            .outline()
                            .compact()
                            .small()
                            .disabled(self.loading)
                            .label(
                                rust_i18n::t!(match (self.loading, self.agents.is_some()) {
                                    (true, _) => "settings.registry.loading",
                                    (false, true) => "settings.registry.reload",
                                    (false, false) => "settings.registry.browse",
                                })
                                .to_string(),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                    ),
            )
            .children(self.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(error)
            }))
            .when(self.agents.is_some() && rows.is_empty(), |this| {
                this.child(muted(rust_i18n::t!("settings.registry.none").to_string()))
            })
            .when(!rows.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("registry-agents")
                        .w_full()
                        .max_h(px(420.))
                        .pr_2()
                        .overflow_y_scroll()
                        .children(rows),
                )
            })
    }
}
