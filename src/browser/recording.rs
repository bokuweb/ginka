//! Recording is local to one visible tab. Agents can request, never confirm.
use super::*;
use ginka_core::repro::{MAX_MS, Recording};
use std::rc::Rc;

const INSTALL: &str = include_str!("record.js");

#[derive(Default)]
pub(super) enum Recorder {
    #[default]
    Idle,
    Confirm(String),
    Running(Box<Session>),
    Review(Rc<Recording>, u32),
    Playing(Rc<Recording>, u32, Instant),
}

pub(super) struct Session {
    start: Instant,
    origin: String,
    tools: devtools::Tools,
    clip: Recording,
}

impl Recorder {
    pub(super) fn idle(&self) -> bool {
        matches!(self, Self::Idle)
    }
    pub(super) fn changed_site(&self, url: &str) -> bool {
        match self {
            Self::Running(s) => origin(url).as_ref() != Some(&s.origin),
            Self::Confirm(site) => origin(url).as_ref() != Some(site),
            _ => false,
        }
    }

    pub(super) fn loaded(&mut self, view: &Webview, url: &str) {
        if let Self::Running(s) = self
            && origin(url).as_ref() == Some(&s.origin)
        {
            s.clip.navigate(s.start.elapsed().as_millis() as u32, url);
            view.eval(INSTALL);
        }
    }
    pub(super) fn receive(&mut self, data: &str) {
        if let Self::Running(s) = self
            && data.len() < 2048
            && let Ok(v) = serde_json::from_str(data)
        {
            s.clip.action(s.start.elapsed().as_millis() as u32, &v);
        }
    }
}

impl BrowserPane {
    pub(super) fn request_recording(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if !self.visible || self.loading || !self.recorder.idle() {
            return Err("open an idle, visible browser tab first".into());
        }
        let site = origin(&self.webview.read(cx).url()).ok_or("open a web page first")?;
        self.recorder = Recorder::Confirm(site);
        cx.notify();
        Ok(())
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        let view = self.webview.read(cx);
        let url = view.url();
        let Recorder::Confirm(site) = &self.recorder else {
            return;
        };
        if !self.visible || self.loading || origin(&url).as_ref() != Some(site) {
            self.stop_recording(cx);
            return;
        }
        let (Some(tools), Some(clip)) = (devtools::Tools::attach(view), Recording::new(&url))
        else {
            self.complaint = Some(
                rust_i18n::t!("surface.browser.capture_failed")
                    .to_string()
                    .into(),
            );
            self.stop_recording(cx);
            return;
        };
        let start = Instant::now();
        self.recorder = Recorder::Running(Box::new(Session {
            start,
            origin: site.clone(),
            tools,
            clip,
        }));
        self.complaint = None;
        view.eval(&inspect_script());
        view.eval(INSTALL);
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Recorder::Running(s) = &mut this.recorder else {
                            return false;
                        };
                        if start != s.start {
                            return false;
                        }
                        let ms = start.elapsed().as_millis() as u32;
                        let view = this.webview.read(cx);
                        if !s.clip.ready() {
                            s.clip.set_viewport(view.viewport_size());
                        }
                        if !this.visible
                            || ms >= MAX_MS
                            || origin(&view.url()).as_ref() != Some(&s.origin)
                            || !s.tools.sample(&mut s.clip, ms).unwrap_or(false)
                            || (!s.clip.ready() && ms > 5000)
                        {
                            this.stop_recording(cx);
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.recorder,
            Recorder::Review(..) | Recorder::Playing(..) | Recorder::Idle
        ) {
            return;
        }
        if let Recorder::Running(mut s) = std::mem::take(&mut self.recorder) {
            let ms = s.start.elapsed().as_millis() as u32;
            if origin(&self.webview.read(cx).url()).as_ref() == Some(&s.origin) {
                let _ = s.tools.collect_sample(&mut s.clip, ms);
            }
            self.webview
                .read(cx)
                .eval("window.__ginkaStopRecording?.()");
            if s.clip.ready() {
                self.recorder = Recorder::Review(Rc::new(s.clip), ms);
            } else {
                self.complaint = Some(
                    rust_i18n::t!("surface.browser.capture_failed")
                        .to_string()
                        .into(),
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn recording_attached(&mut self, clip: &Rc<Recording>, cx: &mut Context<Self>) {
        if let Recorder::Review(current, _) | Recorder::Playing(current, _, _) = &self.recorder
            && Rc::ptr_eq(current, clip)
        {
            self.recorder = Recorder::Idle;
            cx.notify();
        }
    }

    fn preview_recording(&mut self, cx: &mut Context<Self>) {
        let Recorder::Review(clip, duration) = &self.recorder else {
            return;
        };
        let start = Instant::now();
        self.recorder = Recorder::Playing(clip.clone(), *duration, start);
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if !this
                    .update(cx, |this, cx| {
                        let Recorder::Playing(clip, duration, since) = &this.recorder else {
                            return false;
                        };
                        if start != *since {
                            return false;
                        }
                        cx.notify();
                        if !this.visible || start.elapsed().as_millis() >= *duration as u128 {
                            this.recorder = Recorder::Review(clip.clone(), *duration);
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false)
                {
                    break;
                }
            }
        })
        .detach();
    }

    // Cover the live browser without resizing it or forwarding clicks during playback.
    pub(super) fn recording_preview(&self, cx: &App) -> Option<AnyElement> {
        let Recorder::Playing(clip, _, start) = &self.recorder else {
            return None;
        };
        let bytes = clip.preview(start.elapsed().as_millis() as u32)?;
        let image = Image::from_bytes(ImageFormat::Jpeg, bytes.to_vec());
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(Tokens::global(cx).colors().bg_window_opaque())
                .child(
                    img(std::sync::Arc::new(image))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element(),
        )
    }

    pub(super) fn recording_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let discard = Button::new("discard-recording")
            .compact()
            .ghost()
            .label(rust_i18n::t!("surface.browser.discard").to_string())
            .on_click(cx.listener(|this, _, _, cx| {
                this.recorder = Recorder::Idle;
                cx.notify();
            }));
        let label = |text: String| div().flex_1().min_w_0().child(text);
        let row = strip(cx);
        Some(
            match &self.recorder {
                Recorder::Idle => return None,
                Recorder::Confirm(_) => row
                    .child(label(rust_i18n::t!("surface.browser.consent").to_string()))
                    .child(discard)
                    .child(
                        Button::new("start-recording")
                            .compact()
                            .label(rust_i18n::t!("surface.browser.start_recording").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.start_recording(cx))),
                    ),
                Recorder::Running(s) => row
                    .child(label(format!(
                        "●  0:{:02} / 1:00",
                        s.start.elapsed().as_secs()
                    )))
                    .child(
                        Button::new("stop-recording")
                            .compact()
                            .label(rust_i18n::t!("surface.browser.stop_recording").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.stop_recording(cx))),
                    ),
                Recorder::Playing(_, ms, start) => row
                    .child(label(format!(
                        "{:.1} / {:.1}s",
                        start.elapsed().as_secs_f32(),
                        *ms as f32 / 1000.
                    )))
                    .child(
                        Button::new("stop-preview")
                            .compact()
                            .label(rust_i18n::t!("surface.browser.stop_recording").to_string())
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Recorder::Playing(clip, ms, _) = &this.recorder {
                                    this.recorder = Recorder::Review(clip.clone(), *ms);
                                    cx.notify();
                                }
                            })),
                    ),
                Recorder::Review(clip, ms) => row
                    .child(
                        Button::new("preview-recording")
                            .compact()
                            .ghost()
                            .label(rust_i18n::t!("surface.browser.preview_recording").to_string())
                            .on_click(cx.listener(|this, _, _, cx| this.preview_recording(cx))),
                    )
                    .child(label(format!(
                        "{:.1}s · {}",
                        *ms as f32 / 1000.,
                        rust_i18n::t!("surface.browser.record_steps", count = clip.steps())
                    )))
                    .child(discard)
                    .child(
                        Button::new("attach-recording")
                            .compact()
                            .label(rust_i18n::t!("surface.browser.attach_recording").to_string())
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Recorder::Review(clip, ms) = &this.recorder {
                                    cx.emit(BrowserEvent::Repro(clip.clone(), *ms));
                                }
                            })),
                    ),
            }
            .into_any_element(),
        )
    }
}
