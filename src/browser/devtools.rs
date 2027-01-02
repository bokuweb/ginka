//! A private observer on the active CEF host. No debugging socket and no
//! arbitrary protocol commands on the agent-facing API.

use super::{
    AsyncApp, BrowserAction, BrowserPage, BrowserPane, Instant, LOOK_AGAIN, PAGE_WITHIN,
    WeakEntity, Webview, ask_page, gone, settle,
};
use cef::{rc::Rc as _, *};
use ginka_protocol::model::FileImage;
use serde_json::{Value as Json, json};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc as Local,
};

#[derive(Default)]
struct Trace {
    console: VecDeque<String>,
    network: VecDeque<String>,
    requests: HashMap<String, String>,
    waiting: Option<i32>,
    capture: Option<Result<String, String>>,
}

fn record(lines: &mut VecDeque<String>, line: String) {
    if lines.len() >= 100 {
        lines.pop_front();
    }
    lines.push_back(line.chars().take(512).collect());
}

impl Trace {
    fn event(&mut self, method: &str, p: &Json) {
        let id = p["requestId"].as_str().unwrap_or_default();
        match method {
            "Runtime.consoleAPICalled" => {
                let mut line = p["type"].as_str().unwrap_or("log").to_owned();
                for arg in p["args"].as_array().into_iter().flatten().take(10) {
                    let text = match &arg["value"] {
                        Json::String(s) => s.clone(),
                        Json::Null => arg["description"].as_str().unwrap_or_default().to_owned(),
                        value => value.to_string(),
                    };
                    if text.starts_with(gpui_cef::MESSAGE_PREFIX) {
                        return;
                    }
                    line.push(' ');
                    line.extend(text.chars().take(512));
                }
                record(&mut self.console, line);
            }
            "Runtime.exceptionThrown" => {
                let d = &p["exceptionDetails"];
                let text = d["exception"]["description"]
                    .as_str()
                    .or_else(|| d["text"].as_str())
                    .unwrap_or("unknown");
                record(&mut self.console, format!("exception {text}"));
            }
            "Network.requestWillBeSent" => {
                let request = &p["request"];
                let Ok(url) = url::Url::parse(request["url"].as_str().unwrap_or_default()) else {
                    return;
                };
                if !matches!(url.scheme(), "http" | "https") {
                    return;
                }
                if self.requests.len() >= 256 {
                    self.requests.clear();
                }
                let verb = request["method"].as_str().unwrap_or("?");
                let path: String = url.path().chars().take(256).collect();
                self.requests.insert(
                    id.into(),
                    format!("{verb} {}{path}", url.origin().ascii_serialization()),
                );
            }
            "Network.responseReceived" | "Network.loadingFailed" => {
                if let Some(label) = self.requests.remove(id) {
                    let status = p["errorText"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| p["response"]["status"].to_string());
                    record(&mut self.network, format!("{label} {status}"));
                }
            }
            _ => {}
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Observer {
        trace: Local<RefCell<Trace>>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_event(
            &self,
            _browser: Option<&mut Browser>,
            method: Option<&CefString>,
            params: Option<&[u8]>,
        ) {
            let (Some(method), Some(params)) = (method, params) else { return };
            let method = method.to_string();
            if params.len() > 256 * 1024 || !matches!(
                method.as_str(),
                "Runtime.consoleAPICalled" | "Runtime.exceptionThrown" |
                "Network.requestWillBeSent" | "Network.responseReceived" | "Network.loadingFailed"
            ) {
                return;
            }
            if let Ok(data) = serde_json::from_slice(params) {
                self.trace.borrow_mut().event(&method, &data);
            }
        }

        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: i32,
            success: i32,
            result: Option<&[u8]>,
        ) {
            let mut state = self.trace.borrow_mut();
            if state.waiting != Some(message_id) {
                return;
            }
            state.waiting = None;
            state.capture = Some(decode_capture(success != 0, result));
        }
    }
}

fn decode_capture(success: bool, result: Option<&[u8]>) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Capture {
        data: String,
    }
    result
        .filter(|bytes| success && bytes.len() <= 12 * 1024 * 1024)
        .and_then(|bytes| serde_json::from_slice::<Capture>(bytes).ok())
        .map(|capture| capture.data)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Chromium could not capture the viewport within 12 MiB".into())
}

pub(super) struct Tools {
    _registration: Registration,
    host: BrowserHost,
    trace: Local<RefCell<Trace>>,

    baseline: Option<FileImage>,
}

impl Tools {
    fn observer(view: &Webview) -> Option<Self> {
        let host = view.host()?;
        let trace = Local::new(RefCell::new(Trace::default()));
        let mut observer = Observer::new(trace.clone());
        let registration = host.add_dev_tools_message_observer(Some(&mut observer))?;
        Some(Self {
            _registration: registration,
            host,
            trace,

            baseline: None,
        })
    }

    pub(super) fn attach(view: &Webview) -> Option<Self> {
        let mut tools = Self::observer(view)?;
        tools.send("Runtime.enable", json!({})).ok()?;
        tools
            .send("Network.enable", json!({"maxPostDataSize":0}))
            .ok()?;
        Some(tools)
    }

    fn send(&mut self, method: &str, params: Json) -> Result<(), String> {
        static NEXT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if method == "Page.captureScreenshot" {
            self.trace.borrow_mut().waiting = Some(id);
        }
        let bytes = json!({"id":id,"method":method,"params":params}).to_string();
        if self.host.send_dev_tools_message(Some(bytes.as_bytes())) == 0 {
            return Err(format!("Chromium refused {method}"));
        }
        Ok(())
    }

    pub(super) fn reset_logs(&mut self) {
        let mut state = self.trace.borrow_mut();
        state.console.clear();
        state.network.clear();
        state.requests.clear();
    }

    fn begin_capture(&mut self, compare: bool) -> Result<(), String> {
        if compare && self.baseline.is_none() {
            return Err("take a screenshot in this tab first".into());
        }
        {
            let mut trace = self.trace.borrow_mut();
            trace.capture = None;
        }
        self.send(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":85,"fromSurface":true,"captureBeyondViewport":false}),
        )
    }

    pub(super) fn collect_sample(
        &mut self,
        recording: &mut ginka_core::repro::Recording,
        ms: u32,
    ) -> Result<bool, String> {
        {
            let mut trace = self.trace.borrow_mut();
            for line in trace.console.drain(..) {
                recording.console(ms, &line);
            }
            for line in trace.network.drain(..) {
                recording.network(ms, &line);
            }
            if let Some(data) = trace.capture.take()
                && !recording.frame(ms, &data?)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn sample(
        &mut self,
        recording: &mut ginka_core::repro::Recording,
        ms: u32,
    ) -> Result<bool, String> {
        if !self.collect_sample(recording, ms)? {
            return Ok(false);
        }
        if self.trace.borrow().waiting.is_some() {
            return Ok(true);
        }
        self.send(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":60,"fromSurface":true,"captureBeyondViewport":false}),
        )?;
        Ok(true)
    }

    fn finish_capture(&mut self, compare: bool) -> Option<Result<Vec<FileImage>, String>> {
        let data = self.trace.borrow_mut().capture.take()?;
        Some(data.map(|data_base64| {
            let image = FileImage {
                media_type: "image/jpeg".into(),
                data_base64,
            };
            if compare {
                self.baseline.iter().cloned().chain([image]).collect()
            } else {
                self.baseline = Some(image.clone());
                vec![image]
            }
        }))
    }

    fn pointer(&self, action: &BrowserAction, width: u32, height: u32) -> Result<(), String> {
        let (x, y, end) = match *action {
            BrowserAction::ClickAt { x, y } | BrowserAction::Hover { x, y } => (x, y, None),
            BrowserAction::Drag { x, y, to_x, to_y } => (x, y, Some((to_x, to_y))),
            _ => return Err("expected a pointer action".into()),
        };
        let (tx, ty) = end.unwrap_or((x, y));
        if x.max(tx) >= width || y.max(ty) >= height {
            return Err(format!("outside the {width}x{height} CSS viewport"));
        }
        let mut event = cef::MouseEvent {
            x: x as i32,
            y: y as i32,
            modifiers: 0,
        };
        self.host.send_mouse_move_event(Some(&event), 0);
        if matches!(action, BrowserAction::Hover { .. }) {
            return Ok(());
        }
        event.modifiers = 1 << 4; // EVENTFLAG_LEFT_MOUSE_BUTTON
        self.host
            .send_mouse_click_event(Some(&event), MouseButtonType::LEFT, 0, 1);
        if end.is_some() {
            for step in 1..=16 {
                event.x = ((16 - step) * x as i64 + step * tx as i64).div_euclid(16) as i32;
                event.y = ((16 - step) * y as i64 + step * ty as i64).div_euclid(16) as i32;
                self.host.send_mouse_move_event(Some(&event), 0);
            }
        }
        event.modifiers = 0;
        self.host
            .send_mouse_click_event(Some(&event), MouseButtonType::LEFT, 1, 1);
        Ok(())
    }
}

impl BrowserPane {
    /// Only the local toolbar can open the editor. No log subscriptions,
    /// agent grants, comparison baseline or draft uploads are needed.
    pub(super) fn annotate(&mut self, cx: &mut gpui::Context<Self>) {
        use base64::Engine as _;
        if self.acting || self.loading {
            return;
        }
        let view = self.webview.read(cx);
        let url = view.url();
        let size = view.viewport_size();
        let tab = self.active;
        let failure = || {
            rust_i18n::t!("surface.browser.capture_failed")
                .to_string()
                .into()
        };
        let Some(mut tools) = Tools::observer(view) else {
            self.complaint = Some(failure());
            cx.notify();
            return;
        };
        if tools.begin_capture(false).is_err() {
            self.complaint = Some(failure());
            cx.notify();
            return;
        }
        self.acting = true;
        self.complaint = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let start = Instant::now();
            let image = loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                if let Some(reply) = tools.trace.borrow_mut().capture.take() {
                    break reply.ok().and_then(|data| {
                        base64::engine::general_purpose::STANDARD.decode(data).ok()
                    });
                }
                if start.elapsed() > PAGE_WITHIN {
                    break None;
                }
            };
            // Capture the full observer, not just its trace. Dropping the
            // CEF registration before the callback loses the screenshot.
            drop(tools);
            this.update(cx, |pane, cx| {
                pane.acting = false;
                cx.notify();
                if !pane.visible || pane.active != tab || pane.webview.read(cx).url() != url {
                    return;
                }
                if let Some(bytes) = image.filter(|b| b.starts_with(&[0xff, 0xd8, 0xff])) {
                    let jpeg = gpui::Image::from_bytes(gpui::ImageFormat::Jpeg, bytes);
                    cx.emit(super::BrowserEvent::Annotate(
                        std::sync::Arc::new(jpeg),
                        size,
                    ));
                } else {
                    pane.complaint = Some(failure());
                }
            })
            .ok();
        })
        .detach();
    }
}

pub(super) async fn run(
    pane: &WeakEntity<BrowserPane>,
    action: &BrowserAction,
    cx: &mut AsyncApp,
) -> Result<BrowserPage, String> {
    let compare = matches!(action, BrowserAction::Compare);
    fn update<T>(
        pane: &WeakEntity<BrowserPane>,
        cx: &mut AsyncApp,
        op: impl FnOnce(&mut Tools) -> Result<T, String>,
    ) -> Result<T, String> {
        pane.update(cx, |this, cx| {
            this.check_access(cx)?;
            let tools = this
                .tools
                .as_mut()
                .ok_or("the Chromium observer is unavailable")?;
            op(tools)
        })
        .map_err(gone)?
    }
    let mut page = BrowserPage::default();
    match action {
        BrowserAction::Screenshot | BrowserAction::Compare => {
            update(pane, cx, |t| t.begin_capture(compare))?;
            let start = Instant::now();
            loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                let result = update(pane, cx, |t| Ok(t.finish_capture(compare)))?;
                if let Some(images) = result {
                    page.images = images?;
                    break;
                }
                if start.elapsed() > PAGE_WITHIN {
                    return Err("viewport capture timed out".into());
                }
            }
        }
        BrowserAction::Network | BrowserAction::Console => {
            update(pane, cx, |t| {
                let trace = t.trace.borrow();
                let lines = if matches!(action, BrowserAction::Network) {
                    &trace.network
                } else {
                    &trace.console
                };
                page.value = Some(lines.iter().cloned().collect::<Vec<_>>().join("\n"));
                Ok(())
            })?;
        }
        _ => {
            let (width, height) = pane
                .update(cx, |this, cx| this.webview.read(cx).viewport_size())
                .map_err(gone)?;
            update(pane, cx, |t| t.pointer(action, width, height))?;
            pane.update(cx, |this, cx| {
                this.pointer = match *action {
                    BrowserAction::Drag { to_x, to_y, .. } => Some((to_x, to_y)),
                    BrowserAction::ClickAt { x, y } | BrowserAction::Hover { x, y } => Some((x, y)),
                    _ => None,
                };
                cx.notify();
            })
            .map_err(gone)?;
            settle(pane, false, cx).await?;
            return ask_page(pane, &BrowserAction::Read, true, cx).await;
        }
    }
    pane.update(cx, |this, cx| {
        let view = this.webview.read(cx);
        page.url = view.url();
        page.title = view.title();
        (page.width, page.height) = view.viewport_size();
    })
    .map_err(gone)?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_a_successful_nonempty_reply() {
        let data = br#"{"data":"aGk="}"#;
        assert_eq!(decode_capture(true, Some(data)).unwrap(), "aGk=");
        assert!(decode_capture(false, Some(data)).is_err());
        assert!(decode_capture(true, Some(br#"{"data":""}"#)).is_err());
        assert!(decode_capture(true, None).is_err());
    }

    #[test]
    fn network_keeps_outcomes_but_not_query_credentials_headers_or_payloads() {
        let mut state = Trace::default();
        state.event(
            "Network.requestWillBeSent",
            &json!({"requestId":"r","request":{
            "method":"POST","url":"https://user:secret@localhost:4000/items?token=secret#secret",
            "postData":"secret","headers":{"Authorization":"secret"}}}),
        );
        state.event(
            "Network.responseReceived",
            &json!({"requestId":"r","response":{"status":503}}),
        );
        assert_eq!(state.network[0], "POST https://localhost:4000/items 503");
        assert!(state.requests.is_empty());
    }

    #[test]
    fn console_is_bounded_and_omits_bridge_messages() {
        let mut state = Trace::default();
        for n in 0..120 {
            state.event(
                "Runtime.consoleAPICalled",
                &json!({"type":"warn","args":[{"value":n}]}),
            );
        }
        state.event(
            "Runtime.consoleAPICalled",
            &json!({"type":"debug","args":[{"value":gpui_cef::MESSAGE_PREFIX}]}),
        );
        assert_eq!(state.console.len(), 100);
        assert_eq!(state.console.back().unwrap(), "warn 119");
    }
}
