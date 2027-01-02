//! Native workspace browser and its inspect-to-chat bridge.

#![cfg(any(target_os = "macos", target_os = "windows"))]

#[cfg(target_os = "macos")]
mod devtools;
#[cfg(target_os = "macos")]
mod recording;
#[cfg(target_os = "windows")]
impl BrowserPane {
    fn recording_strip(&self, _: &mut Context<Self>) -> Option<AnyElement> {
        None
    }
}
mod tabs;
use std::collections::{BTreeMap, HashSet};

use ginka_core::browser::{BrowserCapture, sanitize_capture};
use ginka_protocol::model::{BrowserAction, BrowserPage};
use ginka_ui::Tokens;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_cef::{Webview, WebviewEvent, WebviewOptions};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex};
use serde::Deserialize;
use std::time::{Duration, Instant};

/// A browser selection ready to be reviewed or sent to the active agent.
pub enum BrowserEvent {
    /// The page's untrusted payload after Rust-side validation and bounds.
    Inspected(Box<BrowserCapture>),
    /// A user-initiated local capture, separate from agent access.
    #[cfg(target_os = "macos")]
    Annotate(std::sync::Arc<Image>, (u32, u32)),
    /// A local recording the user wants in their draft.
    #[cfg(target_os = "macos")]
    Repro(std::rc::Rc<ginka_core::repro::Recording>, u32),
    /// A page finished loading: history for the address bar.
    Visited { url: String, title: Option<String> },
    /// The address bar's text changed: time to offer pages from history.
    Typed(String),
}

impl EventEmitter<BrowserEvent> for BrowserPane {}

#[derive(Deserialize)]
struct InspectEnvelope {
    kind: String,
    capture: BrowserCapture,
}

/// Whether the browser engine came up, set once at startup. On macOS it only
/// can inside the bundled app, where Chromium's framework and helpers are.
pub struct BrowserEngine {
    /// Why there is no browser, when there is none.
    pub status: Result<(), String>,
    /// The engine, for what belongs to it rather than to one page — the
    /// cookie store.
    pub runtime: Option<gpui_cef::Runtime>,
}

impl Global for BrowserEngine {}

/// One browser view with toolbar state scoped to the selected workspace.
pub struct BrowserPane {
    webview: Entity<Webview>,
    window: AnyWindowHandle,
    #[cfg(target_os = "macos")]
    profile: cef::RequestContext,
    tabs: BTreeMap<u32, Entity<Webview>>,
    active: u32,
    last_tab: u32,
    grants: HashSet<String>,
    requested: String,
    generation: u64,
    #[cfg(target_os = "macos")]
    tools: Option<devtools::Tools>,
    #[cfg(target_os = "macos")]
    recorder: recording::Recorder,
    address: Entity<InputState>,
    /// The page's address as the address bar last took it over.
    shown_url: String,
    /// The address bar has the keyboard, so what is in it is the user's.
    typing: bool,
    inspecting: bool,
    visible: bool,
    /// A page was loading when the view last changed; its finishing is when
    /// the inspector is installed and the visit recorded.
    loading: bool,
    complaint: Option<SharedString>,
    /// Pages from this workspace's history that match what is typed.
    suggestions: Vec<ginka_protocol::model::VisitedPage>,
    /// Find in the page, while its field is open.
    finding: Option<Entity<InputState>>,
    /// Bringing Chrome's cookies over, while that is under way.
    import: CookieImport,
    /// The size the page is shown at, when it is not the panel's.
    viewport: Option<(u32, u32)>,
    /// The sizes are offered under the toolbar.
    choosing_viewport: bool,
    /// Whether the less used actions are out, where they are a row
    /// ([`BrowserPane::more_strip`]).
    more_open: bool,
    /// Whether agents may use this browser.
    agents: AgentUse,
    /// An agent's action is under way; the next one waits for it.
    acting: bool,
    pointer: Option<(u32, u32)>,
    /// How many scripts were run for agents, which tells their answers apart.
    calls: u64,
    /// The answer to the last of them, once the page gave it.
    reply: Option<ginka_ui::browser::AgentReply>,
}

/// Each permission covers one web origin within this workspace and window.
#[derive(Clone, Copy, PartialEq)]
enum AgentUse {
    /// Nobody has asked, or the user took it back.
    Off,
    /// An agent waits for the user to say.
    Asked,
    Allowed,
    /// The user said no to the one that waits.
    Refused,
}

/// How long an agent waits for the user to allow it.
const ALLOW_WITHIN: Duration = Duration::from_secs(60);
/// How long a page has to answer a script, or to show what is waited for.
const PAGE_WITHIN: Duration = Duration::from_secs(15);
/// How often an action under way looks again at what it waits for.
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// Where bringing Chrome's cookies over has got to.
#[derive(Clone, PartialEq)]
enum CookieImport {
    Idle,
    /// Which Chrome profile to read.
    Choosing(Vec<ginka_core::chrome_cookies::ChromeProfile>),
    /// Said what will happen; waiting for a yes.
    Confirming(ginka_core::chrome_cookies::ChromeProfile),
    Running,
    /// How it went, in a sentence.
    Done(SharedString),
}

impl BrowserPane {
    /// Create a browser view in this window, or say why there is none.
    pub fn create(
        _workspace: &ginka_protocol::WorkspaceId,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<Entity<Self>, String> {
        if let Some(BrowserEngine {
            status: Err(reason),
            ..
        }) = cx.try_global::<BrowserEngine>()
        {
            return Err(reason.clone());
        }
        #[cfg(target_os = "macos")]
        let profile = {
            use sha2::{Digest, Sha256};
            let name = format!("{:x}", Sha256::digest(_workspace.0.as_bytes()));
            cx.global::<BrowserEngine>()
                .runtime
                .as_ref()
                .ok_or_else(|| rust_i18n::t!("surface.browser.import.no_engine").to_string())?
                .profile(&name)
                .map_err(|e| e.to_string())?
        };
        #[cfg(target_os = "macos")]
        let webview = cx.new(|cx| {
            Webview::new_in_context(
                window,
                cx,
                WebviewOptions::url("about:blank"),
                Some(profile.clone()),
            )
        });
        #[cfg(target_os = "windows")]
        let webview = cx.new(|cx| Webview::new(window, cx, WebviewOptions::url("about:blank")));
        let address = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("surface.browser.address").to_string())
        });
        let pane = cx.new(|cx| {
            cx.subscribe(
                &address,
                |this: &mut Self, input, event: &InputEvent, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        let value = input.read(cx).value().to_string();
                        this.navigate(&value, cx);
                    }
                    InputEvent::Change if !this.typing => {}
                    InputEvent::Change => {
                        let value = input.read(cx).value().to_string();
                        cx.emit(BrowserEvent::Typed(value));
                    }
                    InputEvent::Focus => this.typing = true,
                    InputEvent::Blur => {
                        this.typing = false;
                        this.suggestions.clear();
                        cx.notify();
                    }
                },
            )
            .detach();
            Self::watch(&webview, cx);
            Self {
                webview,
                window: window.window_handle(),
                #[cfg(target_os = "macos")]
                profile,
                tabs: BTreeMap::new(),
                active: 1,
                last_tab: 1,
                grants: HashSet::new(),
                requested: String::new(),
                generation: 0,
                #[cfg(target_os = "macos")]
                tools: None,
                #[cfg(target_os = "macos")]
                recorder: Default::default(),
                address,
                shown_url: String::new(),
                typing: false,
                inspecting: false,
                visible: true,
                loading: false,
                complaint: None,
                suggestions: Vec::new(),
                finding: None,
                import: CookieImport::Idle,
                viewport: None,
                choosing_viewport: false,
                more_open: false,
                agents: AgentUse::Off,
                acting: false,
                pointer: None,
                calls: 0,
                reply: None,
            }
        });
        Ok(pane)
    }

    /// A page finished loading: give it the inspector, and record the visit.
    ///
    /// The engine has no scripts that run before each page's own, so the
    /// inspector is installed here, and switched back on if it was on.
    fn page_loaded(&mut self, webview: &Entity<Webview>, cx: &mut Context<Self>) {
        let view = webview.read(cx);
        view.eval(&inspect_script());
        if self.inspecting {
            view.eval("window.__ginkaSetInspect && window.__ginkaSetInspect(true)");
        }
        let url = view.url();
        #[cfg(target_os = "macos")]
        self.recorder.loaded(view, &url);
        let title = view.title();
        if url.starts_with("http://") || url.starts_with("https://") {
            cx.emit(BrowserEvent::Visited {
                url: url.chars().take(4096).collect(),
                title: (!title.is_empty()).then(|| title.chars().take(512).collect()),
            });
        }
    }

    /// Something the page posted: an agent's answer or an inspection, if it is
    /// one.
    fn receive(&mut self, body: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        if let Some(data) = body.strip_prefix("record:") {
            self.recorder.receive(data);
            return;
        }
        if let Some(reply) = ginka_ui::browser::AgentReply::read(body) {
            if self.acting && reply.call == self.calls.to_string() {
                self.reply = Some(reply);
            }
            return;
        }
        match serde_json::from_str::<InspectEnvelope>(body) {
            Ok(envelope) if envelope.kind == "ginka-inspect" => {
                self.inspecting = false;
                self.complaint = None;
                cx.emit(BrowserEvent::Inspected(Box::new(sanitize_capture(
                    envelope.capture,
                ))));
            }
            Ok(_) => {}
            Err(error) => {
                self.complaint = Some(format!("browser inspection: {error}").into());
            }
        }
        cx.notify();
    }

    /// Show or hide the view as workspace navigation changes.
    ///
    /// On macOS the page is drawn by GPUI like anything else, so hiding is not
    /// drawing it; on Windows it is a native child window that has to be told.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if !visible {
            #[cfg(target_os = "macos")]
            self.stop_recording(cx);
            self.inspecting = false;
        }
        #[cfg(target_os = "windows")]
        self.webview.update(cx, |view, _| view.set_visible(visible));
        cx.notify();
    }

    /// Offer these pages under the address bar.
    pub fn set_suggestions(
        &mut self,
        pages: Vec<ginka_protocol::model::VisitedPage>,
        cx: &mut Context<Self>,
    ) {
        self.suggestions = pages;
        cx.notify();
    }

    fn navigate(&mut self, address: &str, cx: &mut Context<Self>) {
        let Some(url) = ginka_ui::browser::resolve_address(address) else {
            return;
        };
        self.complaint = None;
        self.suggestions.clear();
        #[cfg(target_os = "macos")]
        if let Some(tools) = self.tools.as_mut() {
            tools.reset_logs();
        }
        self.webview.read(cx).load_url(&url);
        cx.notify();
    }

    /// Put the page's address in the address bar when it went somewhere,
    /// unless the user is writing there.
    fn follow_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.webview.read(cx).url();
        if self.typing || url == self.shown_url {
            return;
        }
        self.shown_url = url.clone();
        let text = if url == "about:blank" {
            String::new()
        } else {
            url
        };
        let address = self.address.clone();
        window.defer(cx, move |window, cx| {
            address.update(cx, |address, cx| address.set_value(text, window, cx));
        });
    }

    fn back(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.webview.read(cx).go_back();
    }

    fn forward(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.webview.read(cx).go_forward();
    }

    /// Load the page again, or stop while it is still loading.
    fn reload(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let view = self.webview.read(cx);
        if view.is_loading() {
            view.stop();
        } else {
            view.reload();
        }
    }

    /// The page in the user's own browser.
    fn open_outside(&mut self, cx: &mut Context<Self>) {
        let url = self.webview.read(cx).url();
        if url.starts_with("http://") || url.starts_with("https://") {
            cx.open_url(&url);
        }
    }

    /// Open the find field, or close it.
    fn toggle_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.finding.take().is_some() {
            cx.notify();
            return;
        }
        let field = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(rust_i18n::t!("surface.browser.find").to_string())
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        cx.subscribe(&field, |this: &mut Self, field, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { shift, .. } = event {
                let query = field.read(cx).value().to_string();
                this.find(&query, *shift, cx);
            }
        })
        .detach();
        self.finding = Some(field);
        cx.notify();
    }

    /// Find `query` in the page, forwards or back, wrapping around.
    fn find(&mut self, query: &str, backwards: bool, cx: &mut Context<Self>) {
        let Some(script) = ginka_ui::browser::find_script(query, backwards) else {
            return;
        };
        self.webview.read(cx).eval(&script);
    }

    fn toggle_inspect(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.inspecting = !self.inspecting;
        self.complaint = None;
        let enabled = self.inspecting;
        let view = self.webview.read(cx);
        // Installed again in case the page predates it; it ignores a second
        // install.
        view.eval(&inspect_script());
        view.eval(&format!(
            "window.__ginkaSetInspect && window.__ginkaSetInspect({enabled})"
        ));
        cx.notify();
    }
}

impl BrowserPane {
    /// Start bringing Chrome's cookies over: pick a profile, or go straight to
    /// confirming when there is one.
    fn begin_import(&mut self, cx: &mut Context<Self>) {
        if self.import != CookieImport::Idle && !matches!(self.import, CookieImport::Done(_)) {
            self.import = CookieImport::Idle;
            cx.notify();
            return;
        }
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            return;
        };
        let mut profiles =
            ginka_core::chrome_cookies::profiles(&ginka_core::chrome_cookies::chrome_dir(&home));
        profiles.retain(|profile| ginka_core::chrome_cookies::store_path(&profile.dir).is_some());
        self.import = match profiles.len() {
            0 => CookieImport::Done(
                rust_i18n::t!("surface.browser.import.none")
                    .to_string()
                    .into(),
            ),
            1 => CookieImport::Confirming(profiles.remove(0)),
            _ => CookieImport::Choosing(profiles),
        };
        cx.notify();
    }

    /// Read the profile's cookies — macOS asks the user before handing over
    /// Chrome's key — and put them in this browser's own store.
    fn run_import(
        &mut self,
        profile: ginka_core::chrome_cookies::ChromeProfile,
        cx: &mut Context<Self>,
    ) {
        self.import = CookieImport::Running;
        cx.notify();
        let read = cx.background_spawn(async move { read_chrome_cookies(&profile) });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                let outcome = read.and_then(|(name, cookies)| {
                    let runtime = cx
                        .try_global::<BrowserEngine>()
                        .and_then(|engine| engine.runtime.clone())
                        .ok_or_else(|| {
                            rust_i18n::t!("surface.browser.import.no_engine").to_string()
                        })?;
                    let specs: Vec<gpui_cef::CookieSpec> =
                        cookies.iter().map(cookie_spec).collect();
                    #[cfg(target_os = "macos")]
                    let result = runtime.set_profile_cookies(&this.profile, &specs);
                    #[cfg(target_os = "windows")]
                    let result = runtime.set_cookies(&specs);
                    let accepted = result.map_err(|error| error.to_string())?;
                    Ok(rust_i18n::t!(
                        "surface.browser.import.done",
                        count = accepted,
                        profile = name
                    )
                    .to_string())
                });
                this.import = CookieImport::Done(match outcome {
                    Ok(done) => done.into(),
                    Err(error) => rust_i18n::t!("surface.browser.import.failed", error = error)
                        .to_string()
                        .into(),
                });
                // Pages open signed in from here on; the one showing now too.
                this.webview.read(cx).reload();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The strip under the toolbar while cookies are being brought over.
    fn import_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = strip(cx);
        let dismiss = Button::new("import-dismiss")
            .ghost()
            .compact()
            .label(rust_i18n::t!("surface.browser.dismiss").to_string())
            .on_click(cx.listener(|this, _, _, cx| {
                this.import = CookieImport::Idle;
                cx.notify();
            }));
        Some(match &self.import {
            CookieImport::Idle => return None,
            CookieImport::Choosing(profiles) => row
                .child(div().child(rust_i18n::t!("surface.browser.import.choose").to_string()))
                .children(profiles.iter().enumerate().map(|(index, profile)| {
                    let chosen = profile.clone();
                    Button::new(("import-profile", index))
                        .compact()
                        .label(profile.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.import = CookieImport::Confirming(chosen.clone());
                            cx.notify();
                        }))
                }))
                .child(div().flex_1())
                .child(dismiss)
                .into_any_element(),
            CookieImport::Confirming(profile) => {
                let chosen = profile.clone();
                row.child(
                    div().flex_1().min_w_0().child(
                        rust_i18n::t!("surface.browser.import.confirm", profile = profile.name)
                            .to_string(),
                    ),
                )
                .child(
                    Button::new("import-go")
                        .compact()
                        .label(rust_i18n::t!("surface.browser.import.go").to_string())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.run_import(chosen.clone(), cx)),
                        ),
                )
                .child(dismiss)
                .into_any_element()
            }
            CookieImport::Running => row
                .child(rust_i18n::t!("surface.browser.import.running").to_string())
                .into_any_element(),
            CookieImport::Done(message) => row
                .child(div().flex_1().min_w_0().child(message.clone()))
                .child(dismiss)
                .into_any_element(),
        })
    }
}

fn origin(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

/// What agents do here.
impl BrowserPane {
    /// Whether the requested origin still needs approval.
    pub fn agents_need_leave(&self, action: &BrowserAction, cx: &App) -> bool {
        self.destination(action, cx)
            .is_ok_and(|key| !key.is_empty() && !self.grants.contains(&key))
    }

    fn destination(&self, action: &BrowserAction, cx: &App) -> Result<String, String> {
        let address = match action {
            BrowserAction::Open { url } | BrowserAction::NewTab { url } => {
                ginka_ui::browser::agent_address(url)?
            }
            BrowserAction::SwitchTab { tab } if *tab != self.active => {
                self.tabs.get(tab).ok_or("no such tab")?.read(cx).url()
            }
            BrowserAction::Handoff => return Ok(String::new()),
            _ => self.webview.read(cx).url(),
        };
        if address == "about:blank"
            && matches!(
                action,
                BrowserAction::Tabs
                    | BrowserAction::SwitchTab { .. }
                    | BrowserAction::CloseTab
                    | BrowserAction::Resize { .. }
            )
        {
            return Ok(address);
        }
        origin(&address).ok_or_else(|| "open an HTTP or HTTPS page first".into())
    }

    fn check_access(&self, cx: &App) -> Result<(), String> {
        let url = self.webview.read(cx).url();
        if self.agents == AgentUse::Allowed
            && origin(&url).is_some_and(|key| self.grants.contains(&key))
        {
            return Ok(());
        }
        Err(
            "browser access changed or the page moved to another origin; ask to read it again"
                .into(),
        )
    }

    fn refresh_tools(&mut self, _cx: &App) {
        #[cfg(target_os = "macos")]
        {
            if self.check_access(_cx).is_err() {
                self.tools = None;
            } else if self.tools.is_none() {
                self.tools = devtools::Tools::attach(self.webview.read(_cx));
            }
        }
    }

    /// Serialize the prompt with the action so two requests cannot share an
    /// approval for different sites. Revocation cancels queued requests.
    pub fn act(
        &mut self,
        action: BrowserAction,
        cx: &mut Context<Self>,
    ) -> Task<Result<BrowserPage, String>> {
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let queued = Instant::now();
            while this
                .update(cx, |this, _| std::mem::replace(&mut this.acting, true))
                .map_err(gone)?
            {
                if queued.elapsed() > Duration::from_secs(10) {
                    return Err(
                        "browser is busy, try again when the previous action finishes".to_owned(),
                    );
                }
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
            let outcome = async {
                let key = this
                    .update(cx, |this, cx| -> Result<String, String> {
                        if generation != this.generation {
                            return Err("browser request cancelled".to_owned());
                        }
                        let key = this.destination(&action, cx)?;
                        if !key.is_empty() && !this.grants.contains(&key) {
                            this.requested = key.clone();
                            this.agents = AgentUse::Asked;
                        }
                        cx.notify();
                        Ok(key)
                    })
                    .map_err(gone)??;
                if !key.is_empty() {
                    let asked = Instant::now();
                    loop {
                        let allowed = this
                            .update(cx, |this, cx| {
                                if generation != this.generation
                                    || this.destination(&action, cx)? != key
                                {
                                    return Err("browser request cancelled or destination changed"
                                        .to_owned());
                                }
                                match this.agents {
                                    AgentUse::Allowed if this.grants.contains(&key) => Ok(true),
                                    AgentUse::Asked if asked.elapsed() < ALLOW_WITHIN => Ok(false),
                                    _ => {
                                        Err("browser permission was refused or expired".to_owned())
                                    }
                                }
                            })
                            .map_err(gone)??;
                        if allowed {
                            break;
                        }
                        cx.background_executor().timer(LOOK_AGAIN).await;
                    }
                }
                perform(&this, action, cx).await
            }
            .await;
            this.update(cx, |this, cx| {
                this.acting = false;
                this.pointer = None;
                if this.agents == AgentUse::Asked {
                    this.let_agents(AgentUse::Off, cx);
                }
                cx.notify();
            })
            .ok();
            outcome
        })
    }

    fn let_agents(&mut self, agents: AgentUse, cx: &mut Context<Self>) {
        if agents == AgentUse::Allowed {
            self.grants.insert(self.requested.clone());
        } else {
            self.grants.clear();
            self.generation += 1;
        }
        self.agents = agents;
        self.refresh_tools(cx);
        cx.notify();
    }

    fn set_viewport(&mut self, size: Option<(u32, u32)>, cx: &mut Context<Self>) {
        self.viewport = size.map(ginka_ui::browser::viewport);
        cx.notify();
    }

    /// The strip that asks the user to let agents in.
    fn agent_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.agents != AgentUse::Asked {
            return None;
        }
        Some(
            strip(cx)
                .child(
                    div().flex_1().min_w_0().child(
                        rust_i18n::t!(
                            "surface.browser.agent.ask",
                            origin = self.requested.as_str()
                        )
                        .to_string(),
                    ),
                )
                .child(
                    Button::new("browser-agent-allow")
                        .compact()
                        .primary()
                        .label(rust_i18n::t!("surface.browser.agent.allow").to_string())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.let_agents(AgentUse::Allowed, cx)),
                        ),
                )
                .child(
                    Button::new("browser-agent-refuse")
                        .compact()
                        .ghost()
                        .label(rust_i18n::t!("surface.browser.agent.refuse").to_string())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.let_agents(AgentUse::Refused, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The strip that offers sizes to show the page at.
    fn viewport_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.choosing_viewport {
            return None;
        }
        let choice =
            |id: usize, label: String, size: Option<(u32, u32)>, cx: &mut Context<Self>| {
                Button::new(("browser-viewport", id))
                    .compact()
                    .small()
                    .when(self.viewport != size, |button| button.ghost())
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_viewport(size, cx)))
            };
        let mut choices = vec![choice(
            0,
            rust_i18n::t!("surface.browser.viewport.fit").to_string(),
            None,
            cx,
        )];
        for (index, (name, size)) in ginka_ui::browser::VIEWPORTS.into_iter().enumerate() {
            let label = format!("{} {}×{}", rust_i18n::t!(name), size.0, size.1);
            choices.push(choice(index + 1, label, Some(size), cx));
        }
        Some(
            strip(cx)
                .flex_wrap()
                .children(choices)
                .when_some(self.viewport, |this, (width, height)| {
                    this.child(
                        Button::new("browser-viewport-turn")
                            .compact()
                            .small()
                            .ghost()
                            .label(rust_i18n::t!("surface.browser.viewport.turn").to_string())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_viewport(Some((height, width)), cx)
                            })),
                    )
                })
                .into_any_element(),
        )
    }
}

/// What the toolbar keeps behind its last button: used now and then, and worth
/// less than the room it took from the address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum More {
    /// Another page.
    NewTab,
    /// Find text in the page.
    Find,
    /// Show the page at a device's size.
    Viewport,
    /// Record what is done in the page.
    #[cfg(target_os = "macos")]
    Record,
    /// Open the page in the reader's own browser.
    Outside,
    /// Bring Chrome's cookies over; offered on macOS.
    Import,
}

/// One row of the menu: what it does, its mark and words, whether it can be
/// done now and whether it is on.
struct MoreItem {
    what: More,
    icon: Icon,
    label: String,
    enabled: bool,
    on: bool,
}

impl BrowserPane {
    fn more_items(&self, cx: &App) -> Vec<MoreItem> {
        let item = |what, icon: Icon, label: String| MoreItem {
            what,
            icon,
            label,
            enabled: true,
            on: false,
        };
        let url = self.webview.read(cx).url();
        let on_site = url.starts_with("http://") || url.starts_with("https://");
        let mut items = vec![
            MoreItem {
                enabled: !self.acting && self.can_add_tab(),
                ..item(
                    More::NewTab,
                    IconName::Plus.into(),
                    rust_i18n::t!("surface.browser.tab.new").to_string(),
                )
            },
            MoreItem {
                on: self.finding.is_some(),
                ..item(
                    More::Find,
                    IconName::Search.into(),
                    rust_i18n::t!("surface.browser.find.menu").to_string(),
                )
            },
            MoreItem {
                on: self.viewport.is_some() || self.choosing_viewport,
                ..item(
                    More::Viewport,
                    IconName::Frame.into(),
                    rust_i18n::t!("surface.browser.viewport").to_string(),
                )
            },
            #[cfg(target_os = "macos")]
            MoreItem {
                enabled: self.recorder.idle() && !self.acting && !self.loading && on_site,
                ..item(
                    More::Record,
                    IconName::Play.into(),
                    rust_i18n::t!("surface.browser.record").to_string(),
                )
            },
            MoreItem {
                enabled: on_site,
                ..item(
                    More::Outside,
                    IconName::ExternalLink.into(),
                    rust_i18n::t!("surface.browser.outside").to_string(),
                )
            },
        ];
        if cfg!(target_os = "macos") {
            items.push(item(
                More::Import,
                IconName::CircleUser.into(),
                rust_i18n::t!("surface.browser.import.menu").to_string(),
            ));
        }
        items
    }

    fn do_more(&mut self, what: More, window: &mut Window, cx: &mut Context<Self>) {
        self.more_open = false;
        match what {
            More::NewTab => {
                if !self.acting {
                    let _ = self.new_tab(window, cx);
                }
            }
            More::Find => self.toggle_find(window, cx),
            More::Viewport => self.choosing_viewport = !self.choosing_viewport,
            #[cfg(target_os = "macos")]
            More::Record => {
                let _ = self.request_recording(cx);
            }
            More::Outside => self.open_outside(cx),
            More::Import => self.begin_import(cx),
        }
        cx.notify();
    }

    /// The toolbar's last button. On Windows the page is a native view drawn
    /// above everything GPUI paints, a menu included, so there it opens a row
    /// over the page ([`Self::more_strip`]) instead.
    fn more_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("browser-more")
            .compact()
            .small()
            .icon(IconName::Ellipsis)
            .tooltip(rust_i18n::t!("surface.browser.more").to_string());
        if cfg!(target_os = "windows") {
            return button
                .when(!self.more_open, |button| button.ghost())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.more_open = !this.more_open;
                    cx.notify();
                }))
                .into_any_element();
        }
        let pane = cx.entity();
        button
            .ghost()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                pane.read(cx)
                    .more_items(cx)
                    .into_iter()
                    .fold(menu, |menu, item| {
                        let pane = pane.clone();
                        let what = item.what;
                        menu.item(
                            PopupMenuItem::new(item.label)
                                // A row has room for one mark, and the menu
                                // gives it to the icon over a check.
                                .icon(if item.on {
                                    IconName::Check.into()
                                } else {
                                    item.icon
                                })
                                .disabled(!item.enabled)
                                .on_click(move |_, window, _| {
                                    // Once the menu has gone: closing it gives
                                    // the focus back, which Find is to take.
                                    let pane = pane.clone();
                                    window.on_next_frame(move |window, cx| {
                                        pane.update(cx, |pane, cx| pane.do_more(what, window, cx))
                                    });
                                }),
                        )
                    })
            })
            .into_any_element()
    }

    /// The menu as a row under the toolbar, where a menu would be hidden.
    fn more_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.more_open {
            return None;
        }
        Some(
            strip(cx)
                .flex_wrap()
                .gap_1()
                .children(
                    self.more_items(cx)
                        .into_iter()
                        .enumerate()
                        .map(|(at, item)| {
                            let what = item.what;
                            Button::new(("browser-more-item", at))
                                .compact()
                                .small()
                                .when(!item.on, |button| button.ghost())
                                .icon(item.icon)
                                .label(item.label)
                                .disabled(!item.enabled)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.do_more(what, window, cx)
                                }))
                        }),
                )
                .into_any_element(),
        )
    }

    /// Mark the page up for the agent, where the engine can take its picture.
    #[cfg(target_os = "macos")]
    fn annotate_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let blocked = self.acting || self.loading || origin(&self.webview.read(cx).url()).is_none();
        Some(
            Button::new("browser-annotate")
                .ghost()
                .compact()
                .small()
                .icon(Icon::default().path(ginka_ui::assets::icon::SQUARE_PEN))
                .tooltip(rust_i18n::t!("surface.browser.annotate_tip").to_string())
                .disabled(blocked)
                .on_click(cx.listener(|this, _, _, cx| this.annotate(cx))),
        )
    }

    #[cfg(not(target_os = "macos"))]
    fn annotate_button(&self, _: &mut Context<Self>) -> Option<Button> {
        None
    }

    /// The title of the page in front, once it has one.
    pub fn page_title(&self, cx: &App) -> Option<String> {
        let title = self.webview.read(cx).title();
        let title = title.trim();
        (!title.is_empty() && title != "about:blank").then(|| title.to_string())
    }
}

/// A row under the toolbar.
fn strip(cx: &App) -> Div {
    let tokens = Tokens::global(cx);
    h_flex()
        .w_full()
        .flex_shrink_0()
        .px_3()
        .py_1p5()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(tokens.colors().border_subtle)
        .text_sm()
        .text_color(tokens.colors().text_secondary)
}

fn gone(_: anyhow::Error) -> String {
    "the browser was closed".into()
}

/// Carry out one action and read the page afterwards.
async fn perform(
    pane: &WeakEntity<BrowserPane>,
    action: BrowserAction,
    cx: &mut AsyncApp,
) -> Result<BrowserPage, String> {
    match &action {
        BrowserAction::RequestRecording | BrowserAction::StopRecording => {
            #[cfg(target_os = "macos")]
            return pane
                .update(cx, |this, cx| {
                    this.check_access(cx)?;
                    let message = if matches!(action, BrowserAction::RequestRecording) {
                        this.request_recording(cx)?;
                        "Waiting for the user to start recording. Only the user can attach it."
                    } else {
                        this.stop_recording(cx);
                        "Recording stopped. Any clip stays local until the user attaches it."
                    };
                    Ok(BrowserPage {
                        value: Some(message.into()),
                        ..Default::default()
                    })
                })
                .map_err(gone)?;
            #[cfg(not(target_os = "macos"))]
            return Err("recording needs Chromium on macOS".into());
        }
        BrowserAction::Handoff => {
            pane.update(cx, |this, cx| this.let_agents(AgentUse::Off, cx))
                .map_err(gone)?;
            return Ok(BrowserPage {
                value: Some("Control returned to the user. Wait for them to resume.".into()),
                ..Default::default()
            });
        }
        BrowserAction::Tabs
        | BrowserAction::SwitchTab { .. }
        | BrowserAction::CloseTab
        | BrowserAction::NewTab { .. } => {
            let list = tabs::change(pane, &action, cx)?;
            if !matches!(action, BrowserAction::NewTab { .. }) {
                return Ok(list);
            }
            settle(pane, true, cx).await?;
        }
        BrowserAction::ClickAt { .. }
        | BrowserAction::Hover { .. }
        | BrowserAction::Drag { .. }
        | BrowserAction::Screenshot
        | BrowserAction::Compare
        | BrowserAction::Console
        | BrowserAction::Network => {
            #[cfg(target_os = "macos")]
            return devtools::run(pane, &action, cx).await;
            #[cfg(not(target_os = "macos"))]
            return Err("this action needs Chromium on macOS".into());
        }
        BrowserAction::Open { url } => {
            let url = ginka_ui::browser::agent_address(url)?;
            pane.update(cx, |this, cx| this.navigate(&url, cx))
                .map_err(gone)?;
            settle(pane, true, cx).await?;
        }
        BrowserAction::Back | BrowserAction::Forward | BrowserAction::Reload => {
            pane.update(cx, |this, cx| {
                let view = this.webview.read(cx);
                match action {
                    BrowserAction::Back => view.go_back(),
                    BrowserAction::Forward => view.go_forward(),
                    _ => view.reload(),
                }
            })
            .map_err(gone)?;
            settle(pane, true, cx).await?;
        }
        BrowserAction::Resize { size } => {
            pane.update(cx, |this, cx| this.set_viewport(*size, cx))
                .map_err(gone)?;
            settle(pane, false, cx).await?;
        }
        BrowserAction::Read => {}
        BrowserAction::Evaluate { .. } => return ask_page(pane, &action, false, cx).await,
        BrowserAction::Wait { .. } => {
            let until = Instant::now() + PAGE_WITHIN;
            loop {
                match ask_page(pane, &action, false, cx).await {
                    Ok(_) => break,
                    Err(error) if Instant::now() > until => return Err(error),
                    Err(_) => cx.background_executor().timer(LOOK_AGAIN * 4).await,
                }
            }
        }
        BrowserAction::Click { .. }
        | BrowserAction::Type { .. }
        | BrowserAction::Press { .. }
        | BrowserAction::Scroll { .. } => {
            ask_page(pane, &action, false, cx).await?;
            settle(pane, false, cx).await?;
        }
    }
    ask_page(pane, &BrowserAction::Read, true, cx).await
}

/// Let what was done take effect: a moment for the page to react, and its
/// loading when it went somewhere. A page that takes too long is read as far
/// as it got.
async fn settle(
    pane: &WeakEntity<BrowserPane>,
    going_somewhere: bool,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let started = Instant::now();
    let moment = Duration::from_millis(if going_somewhere { 1_500 } else { 300 });
    let mut loaded = false;
    loop {
        cx.background_executor().timer(LOOK_AGAIN).await;
        let loading = pane
            .update(cx, |this, cx| this.webview.read(cx).is_loading())
            .map_err(gone)?;
        loaded |= loading;
        let waited = started.elapsed();
        if waited > PAGE_WITHIN || (!loading && (waited > moment || (going_somewhere && loaded))) {
            return Ok(());
        }
    }
}

/// Run an action's script in the page and take its answer.
async fn ask_page(
    pane: &WeakEntity<BrowserPane>,
    action: &BrowserAction,
    reads: bool,
    cx: &mut AsyncApp,
) -> Result<BrowserPage, String> {
    pane.update(cx, |this, cx| {
        if !(matches!(action, BrowserAction::Read)
            && this.webview.read(cx).url() == "about:blank"
            && this.grants.contains("about:blank"))
        {
            this.check_access(cx)?;
        }
        this.calls += 1;
        this.reply = None;
        let script = ginka_ui::browser::agent_script(
            action,
            &this.calls.to_string(),
            reads,
            &gpui_cef::post_message_script("reply"),
        );
        // A queued script can arrive in a new document. Bind it to the
        // approved origin again in the renderer before running any action.
        let view = this.webview.read(cx);
        let expected = origin(&view.url()).unwrap_or_else(|| "null".to_owned());
        view.eval(&format!(
            "if (location.origin === {expected:?}) {{ {script} }}"
        ));
        Ok::<(), String>(())
    })
    .map_err(gone)??;
    let started = Instant::now();
    loop {
        cx.background_executor().timer(LOOK_AGAIN).await;
        let reply = pane
            .update(cx, |this, cx| -> Result<_, String> {
                if this.webview.read(cx).url() != "about:blank"
                    || !this.grants.contains("about:blank")
                {
                    this.check_access(cx)?;
                }
                if this.agents != AgentUse::Allowed {
                    return Err("the user took the browser back".to_string());
                }
                Ok(this.reply.take())
            })
            .map_err(gone)??;
        if let Some(reply) = reply {
            return reply.outcome();
        }
        if started.elapsed() > PAGE_WITHIN {
            return Err(match action {
                BrowserAction::Evaluate { .. } => {
                    "the page did not answer: the script may not be a valid JavaScript expression, or it takes too long".into()
                }
                _ => "the page did not answer".into(),
            });
        }
    }
}

/// Chrome's key from the Keychain — macOS asks the user first — then the
/// profile's cookies, decrypted. Blocking; run off the main thread.
fn read_chrome_cookies(
    profile: &ginka_core::chrome_cookies::ChromeProfile,
) -> Result<(String, Vec<ginka_core::chrome_cookies::ChromeCookie>), String> {
    use ginka_core::chrome_cookies::{derive_key, read_cookies, store_path};

    let store = store_path(&profile.dir)
        .ok_or_else(|| rust_i18n::t!("surface.browser.import.none").to_string())?;
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-w", "-s", "Chrome Safe Storage"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(rust_i18n::t!("surface.browser.import.declined").to_string());
    }
    let password = String::from_utf8_lossy(&output.stdout);
    let key = derive_key(password.trim_end_matches('\n').as_bytes());
    let cookies = read_cookies(&store, &key).map_err(|error| error.to_string())?;
    Ok((profile.name.clone(), cookies))
}

/// A Chrome cookie as the engine's store takes it.
fn cookie_spec(cookie: &ginka_core::chrome_cookies::ChromeCookie) -> gpui_cef::CookieSpec {
    use ginka_core::chrome_cookies::{SameSite, cookie_domain, cookie_url};
    gpui_cef::CookieSpec {
        url: cookie_url(cookie),
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        domain: cookie_domain(cookie),
        path: cookie.path.clone(),
        secure: cookie.secure,
        http_only: cookie.http_only,
        expires: cookie.expires,
        same_site: match cookie.same_site {
            SameSite::Unspecified => gpui_cef::SameSite::Unspecified,
            SameSite::None => gpui_cef::SameSite::None,
            SameSite::Lax => gpui_cef::SameSite::Lax,
            SameSite::Strict => gpui_cef::SameSite::Strict,
        },
    }
}

/// The inspector, posting what it captures through the engine's message
/// channel (`gpui_cef::post_message_script`'s console route).
fn inspect_script() -> String {
    format!(
        "window.__ginkaPost = (message) => console.debug({prefix:?} + message);\n{INSPECT_SCRIPT}",
        prefix = gpui_cef::MESSAGE_PREFIX,
    )
}

impl Render for BrowserPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::global(cx).clone();
        self.follow_address(window, cx);
        let loading = self.webview.read(cx).is_loading();
        let content = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(self.webview.clone())
            .children(self.pointer.map(|(x, y)| {
                div()
                    .absolute()
                    .left(px(x as f32 - 7.))
                    .top(px(y as f32 - 7.))
                    .size(px(14.))
                    .rounded_full()
                    .bg(tokens.colors().accent)
                    .border_2()
                    .border_color(tokens.colors().bg_surface)
            }));
        #[cfg(target_os = "macos")]
        let content = content.children(self.recording_preview(cx));
        let page = match self.viewport {
            None => div().flex_1().min_h_0().child(content),
            // Never larger than the panel: the page is a native view on
            // Windows, which nothing would clip.
            Some((width, height)) => div()
                .flex_1()
                .min_h_0()
                .flex()
                .justify_center()
                .bg(tokens.colors().bg_surface)
                .child(
                    div()
                        .w(px(width as f32))
                        .h(px(height as f32))
                        .max_w_full()
                        .max_h_full()
                        .flex_shrink_0()
                        .border_x_1()
                        .border_color(tokens.colors().border_subtle)
                        .child(content),
                ),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .h(px(40.))
                    .px_2()
                    .gap_0p5()
                    .items_center()
                    .border_b_1()
                    .border_color(tokens.colors().border_subtle)
                    .child(
                        Button::new("browser-back")
                            .ghost()
                            .compact()
                            .small()
                            .icon(IconName::ArrowLeft)
                            .tooltip(rust_i18n::t!("surface.browser.back").to_string())
                            .on_click(cx.listener(Self::back)),
                    )
                    .child(
                        Button::new("browser-forward")
                            .ghost()
                            .compact()
                            .small()
                            .icon(IconName::ArrowRight)
                            .tooltip(rust_i18n::t!("surface.browser.forward").to_string())
                            .on_click(cx.listener(Self::forward)),
                    )
                    .child(
                        Button::new("browser-reload")
                            .ghost()
                            .compact()
                            .small()
                            .icon(if loading {
                                IconName::Close
                            } else {
                                IconName::RotateCw
                            })
                            .tooltip(if loading {
                                rust_i18n::t!("surface.browser.stop").to_string()
                            } else {
                                rust_i18n::t!("surface.browser.reload").to_string()
                            })
                            .on_click(cx.listener(Self::reload)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .child(ginka_ui::field::input(&self.address).in_toolbar()),
                    )
                    .when(self.agents == AgentUse::Allowed, |this| {
                        this.child(
                            Button::new("browser-agent-off")
                                .compact()
                                .small()
                                .icon(IconName::Bot)
                                .tooltip(rust_i18n::t!("surface.browser.agent.off").to_string())
                                .on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.let_agents(AgentUse::Off, cx)
                                    }),
                                ),
                        )
                    })
                    .child(
                        Button::new("browser-inspect")
                            .compact()
                            .small()
                            .when(!self.inspecting, |button| button.ghost())
                            .icon(IconName::Inspector)
                            .tooltip(rust_i18n::t!("surface.browser.inspect").to_string())
                            .on_click(cx.listener(Self::toggle_inspect)),
                    )
                    .children(self.annotate_button(cx))
                    .child(self.more_button(cx)),
            )
            .children(self.tab_bar(cx))
            .children(self.more_strip(cx))
            .children(
                self.finding
                    .as_ref()
                    .map(|field| strip(cx).child(ginka_ui::field::input(field).in_toolbar())),
            )
            .children(self.recording_strip(cx))
            .children(self.agent_strip(cx))
            .children(self.viewport_strip(cx))
            .children(self.import_strip(cx))
            // Between the toolbar and the page rather than over it: on
            // Windows the page is a native view drawn above everything GPUI
            // paints.
            .when(!self.suggestions.is_empty(), |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .flex_shrink_0()
                        .py_1()
                        .border_b_1()
                        .border_color(tokens.colors().border_subtle)
                        .children(self.suggestions.iter().enumerate().map(|(index, page)| {
                            let url = page.url.clone();
                            h_flex()
                                .id(("browser-suggestion", index))
                                .w_full()
                                .px_3()
                                .py_1()
                                .gap_2()
                                .cursor_pointer()
                                .hover(|this| this.bg(tokens.colors().row_hover()))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.navigate(&url, cx)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .text_color(tokens.colors().text_primary)
                                        .child(
                                            page.title.clone().unwrap_or_else(|| page.url.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .max_w(px(260.))
                                        .truncate()
                                        .text_xs()
                                        .text_color(tokens.colors().text_muted)
                                        .child(page.url.clone()),
                                )
                        })),
                )
            })
            .children(self.complaint.clone().map(|complaint| {
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(tokens.colors().status_error)
                    .child(complaint)
            }))
            .child(page)
    }
}

/// Installed in every page. It is inert until the native toolbar enables it.
/// The page is untrusted, so the Rust boundary still validates every field.
const INSPECT_SCRIPT: &str = r#"
(() => {
  if (window.__ginkaInspectInstalled) return;
  window.__ginkaInspectInstalled = true;
  let enabled = false;
  let hovered = null;
  const overlay = document.createElement('div');
  Object.assign(overlay.style, {
    position: 'fixed', pointerEvents: 'none', zIndex: '2147483647',
    border: '2px solid #4f9cff', background: 'rgba(79,156,255,.12)',
    display: 'none', boxSizing: 'border-box'
  });
  const mount = () => { if (!overlay.isConnected && document.documentElement) document.documentElement.appendChild(overlay); };
  const show = (element) => {
    mount();
    const rect = element.getBoundingClientRect();
    Object.assign(overlay.style, {
      display: 'block', left: `${rect.left}px`, top: `${rect.top}px`,
      width: `${rect.width}px`, height: `${rect.height}px`
    });
  };
  const selector = (element) => {
    if (element.id) return `#${CSS.escape(element.id)}`;
    const parts = [];
    let node = element;
    while (node && node.nodeType === 1 && parts.length < 8) {
      let part = node.tagName.toLowerCase();
      if (node.classList.length) part += '.' + [...node.classList].slice(0, 3).map(x => CSS.escape(x)).join('.');
      if (node.parentElement) {
        const same = [...node.parentElement.children].filter(x => x.tagName === node.tagName);
        if (same.length > 1) part += `:nth-of-type(${same.indexOf(node) + 1})`;
      }
      parts.unshift(part);
      node = node.parentElement;
    }
    return parts.join(' > ').slice(0, 1024);
  };
  const source = (element) => {
    try {
      for (const key of Object.keys(element)) {
        if (!key.startsWith('__reactFiber$')) continue;
        let fiber = element[key];
        while (fiber) {
          const debug = fiber._debugSource;
          if (debug && debug.fileName) return `${debug.fileName}:${debug.lineNumber || 1}:${debug.columnNumber || 1}`.slice(0, 1024);
          fiber = fiber.return;
        }
      }
    } catch (_) {}
    return null;
  };
  const capture = (element) => {
    const rect = element.getBoundingClientRect();
    const style = getComputedStyle(element);
    const attributes = {};
    for (const attribute of [...(element.attributes || [])].slice(0, 64)) {
      attributes[attribute.name.slice(0, 128)] = attribute.value.slice(0, 2048);
    }
    const nearby = [];
    for (const node of [element.previousElementSibling, element.nextElementSibling, element.parentElement]) {
      const text = node && node.innerText && node.innerText.trim();
      if (text) nearby.push(text.slice(0, 2048));
    }
    return {
      page: { url: location.href.slice(0, 4096), title: document.title.slice(0, 2048), viewport_width: innerWidth, viewport_height: innerHeight },
      element: {
        tag_name: element.tagName.toLowerCase(), selector: selector(element),
        text: (element.innerText || element.textContent || '').trim().slice(0, 2048),
        html: (element.parentElement ? element.parentElement.outerHTML : element.outerHTML).slice(0, 8192),
        source: source(element), attributes,
        accessibility_name: element.getAttribute('aria-label') || element.getAttribute('alt') || null,
        bounds: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
        styles: {
          display: style.display, position: style.position, margin: style.margin,
          padding: style.padding, color: style.color, background: style.backgroundColor,
          border: style.border, border_radius: style.borderRadius, font_family: style.fontFamily,
          font_size: style.fontSize, font_weight: style.fontWeight,
          line_height: style.lineHeight, text_align: style.textAlign
        }
      }, nearby_text: nearby, screenshot_reference: null
    };
  };
  addEventListener('mousemove', event => {
    if (!enabled) return;
    const element = document.elementFromPoint(event.clientX, event.clientY);
    if (!element || element === overlay) return;
    hovered = element; show(element);
  }, true);
  addEventListener('click', event => {
    if (!enabled || !hovered) return;
    event.preventDefault(); event.stopPropagation(); event.stopImmediatePropagation();
    const payload = { kind: 'ginka-inspect', capture: capture(hovered) };
    enabled = false; overlay.style.display = 'none';
    window.__ginkaPost(JSON.stringify(payload));
  }, true);
  addEventListener('keydown', event => {
    if (enabled && event.key === 'Escape') window.__ginkaSetInspect(false);
  }, true);
  window.__ginkaSetInspect = value => {
    enabled = Boolean(value); hovered = null; mount();
    overlay.style.display = 'none';
    document.documentElement.style.cursor = enabled ? 'crosshair' : '';
  };
})();
"#;

#[cfg(test)]
mod origin_tests {
    use super::origin;
    #[test]
    fn grants_are_exact_origins() {
        assert_eq!(
            origin("https://example.com:443/x?q=1").as_deref(),
            Some("https://example.com")
        );
        assert_ne!(
            origin("http://localhost:3000"),
            origin("http://localhost:3001")
        );
        assert_ne!(origin("https://a.test"), origin("https://a.test@b.test"));
        assert!(origin("file:///tmp/foo").is_none());
        assert!(origin("data:text/html,x").is_none());
    }
}
