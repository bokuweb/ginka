//! Bounded, local browser evidence and a Playwright regression test draft.
mod movie;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// Stop before the attachment transport's size limit.
pub const MAX_MS: u32 = 60_000;

/// A single tab's in-memory recording. The page can only supply action hints.
#[derive(Default)]
pub struct Recording {
    start: String,
    viewport: Option<[u32; 2]>,
    frames: Vec<(u32, Vec<u8>)>,
    pixels: (u32, u32),
    bytes: usize,
    events: Vec<Value>,
    inputs: usize,
    truncated: bool,
}

fn dimensions(jpeg: &[u8]) -> Option<(u32, u32)> {
    let mut bytes = jpeg.strip_prefix(&[255, 216])?;
    loop {
        let header = bytes.get(..4)?;
        let len = u16::from_be_bytes([header[2], header[3]]) as usize;
        if header[0] != 255 || len < 2 {
            return None;
        }
        let data = bytes.get(2..2 + len)?;
        if matches!(header[1], 192..=194) && len >= 7 {
            let w = u16::from_be_bytes([data[5], data[6]]);
            let h = u16::from_be_bytes([data[3], data[4]]);
            return (w > 0 && h > 0).then_some((w.into(), h.into()));
        }
        bytes = bytes.get(2 + len..)?;
    }
}

fn route(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| {
        format!(
            "{}{}",
            url.origin().ascii_serialization(),
            url.path().chars().take(512).collect::<String>()
        )
    })
}

fn selector(s: &str) -> bool {
    fn name(s: &str) -> bool {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    }
    if s.is_empty() || s.len() > 512 {
        return false;
    }
    if let Some(id) = s.strip_prefix('#') {
        return name(id);
    }
    if let Some(id) = s
        .strip_prefix("[data-testid=\"")
        .and_then(|v| v.strip_suffix("\"]"))
    {
        return name(id);
    }
    s.split('>').all(|part| {
        part.split_once(":nth-of-type(").is_some_and(|(tag, n)| {
            name(tag)
                && n.strip_suffix(')')
                    .and_then(|i| i.parse::<u16>().ok())
                    .is_some_and(|i| i > 0)
        })
    })
}

impl Recording {
    /// Start at an HTTP(S) page without credentials, query or fragment.
    pub fn new(address: &str) -> Option<Self> {
        Some(Self {
            start: route(address)?,
            ..Default::default()
        })
    }

    /// Use the native view's CSS size at capture time, after toolbar layout.
    pub fn set_viewport(&mut self, (w, h): (u32, u32)) {
        if (1..=8192).contains(&w) && (1..=8192).contains(&h) {
            self.viewport.get_or_insert([w, h]);
        }
    }

    /// Number of replayable steps, excluding background diagnostics.
    pub fn steps(&self) -> usize {
        self.events
            .iter()
            .filter(|e| {
                !matches!(
                    e["action"].as_str(),
                    Some("navigation" | "network" | "console")
                )
            })
            .count()
    }

    /// Accept one CEF JPEG. Stop on resize, invalid data or size limit.
    pub fn frame(&mut self, ms: u32, encoded: &str) -> bool {
        let Ok(data) = STANDARD.decode(encoded) else {
            return false;
        };
        let Some(size) = dimensions(&data) else {
            return false;
        };
        // stts holds each frame until the next change, including the final pause.
        if self.frames.last().is_some_and(|(_, last)| last == &data) {
            return true;
        }
        if self.bytes + data.len() > 20 * 1024 * 1024
            || (!self.frames.is_empty() && self.pixels != size)
        {
            return false;
        }
        self.pixels = size;
        self.bytes += data.len();
        self.frames
            .push((if self.frames.is_empty() { 0 } else { ms }, data));
        true
    }

    /// Whether a movie can be assembled.
    pub fn ready(&self) -> bool {
        !self.frames.is_empty()
    }

    fn push(&mut self, ms: u32, mut value: Value) {
        if self.events.len() >= 1000 {
            self.truncated = true;
            return;
        }
        value["ms"] = ms.into();
        self.events.push(value);
    }

    /// Keep navigation separate from actions that triggered it.
    pub fn navigate(&mut self, ms: u32, address: &str) {
        if let Some(url) = route(address) {
            self.push(ms, json!({"action":"navigation","url":url}));
        }
    }

    /// Store severity only. Page messages and exception descriptions may contain secrets.
    pub fn console(&mut self, ms: u32, line: &str) {
        if let Some(level @ ("error" | "exception" | "warning" | "warn")) =
            line.split_whitespace().next()
        {
            self.push(ms, json!({"action":"console","level":level}));
        }
    }

    /// Record method, route and response status without headers, query or body.
    pub fn network(&mut self, ms: u32, line: &str) {
        let mut fields = line.split_whitespace();
        if let (
            Some(method @ ("GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "HEAD")),
            Some(url),
            Some(status),
        ) = (fields.next(), fields.next().and_then(route), fields.next())
        {
            self.push(ms,json!({"action":"network","method":method,"url":url,"status":status.parse::<u16>().ok()}));
        }
    }

    /// Only copy known, validated fields. Never accept text or key sequences.
    pub fn action(&mut self, ms: u32, v: &Value) {
        let point = |x: &str, y: &str| -> Option<[u32; 2]> {
            Some([
                v[x].as_u64()?.min(1000000) as u32,
                v[y].as_u64()?.min(1000000) as u32,
            ])
        };
        let Some(kind) = v["action"].as_str() else {
            return;
        };
        let target = v["target"].as_str().filter(|s| selector(s));
        let mut entry = json!({"action":kind,"target":target});
        match kind {
            "click" | "drag" | "scroll" => {
                let Some(p) = point("x", "y") else {
                    return;
                };
                entry["point"] = json!(p);
                if kind == "drag" {
                    let Some(end) = point("endX", "endY") else {
                        return;
                    };
                    entry["end"] = json!(end);
                }
            }
            "fill" | "select" if target.is_some() => {
                if self
                    .events
                    .iter()
                    .rev()
                    .find(|e| !matches!(e["action"].as_str(), Some("console" | "network")))
                    .is_some_and(|e| e["action"] == kind && e["target"] == entry["target"])
                {
                    return;
                }
                self.inputs += 1;
                entry["variable"] = format!("GINKA_INPUT_{}", self.inputs).into();
            }
            "press"
                if matches!(
                    v["key"].as_str(),
                    Some("Enter" | "Tab" | "Escape" | "ArrowDown" | "ArrowUp")
                ) =>
            {
                entry["key"] = v["key"].clone()
            }
            _ => return,
        }
        if kind == "scroll"
            && self
                .events
                .last()
                .is_some_and(|e| e["action"] == "scroll" && e["target"] == entry["target"])
        {
            self.events.pop();
        }
        self.push(ms, entry);
    }

    /// Return the sample visible at a given point in the movie.
    pub fn preview(&self, ms: u32) -> Option<&[u8]> {
        let index = self.frames.partition_point(|(time, _)| *time <= ms);
        self.frames
            .get(index.checked_sub(1)?)
            .map(|(_, jpeg)| jpeg.as_slice())
    }

    /// Build ordinary attachments only after explicit user confirmation.
    pub fn export(&self, ms: u32) -> Vec<(String, Vec<u8>)> {
        let Some((_, last)) = self.frames.last() else {
            return Vec::new();
        };
        let log = json!({"version":1,"start":self.start,"durationMs":ms,"viewport":self.viewport,"events":self.events,"truncated":self.truncated});
        let spec = include_str!("playwright.ts.in").replace("/*RECORDING*/", &log.to_string());
        vec![
            (
                "repro.mov".into(),
                movie::encode(&self.frames, ms, self.pixels),
            ),
            (
                "repro.json".into(),
                serde_json::to_vec_pretty(&log).expect("JSON value"),
            ),
            ("repro.spec.ts".into(), spec.into_bytes()),
            ("last-frame.jpg".into(), last.clone()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(width: u8) -> String {
        STANDARD.encode([
            255, 216, 255, 224, 0, 2, 255, 192, 0, 7, 8, 0, 20, 0, width, 255, 217,
        ])
    }

    #[test]
    fn log_and_test_only_include_reviewed_fields() {
        let mut r = Recording::new("https://user:SECRET@example.org/app?q=SECRET#SECRET").unwrap();
        assert!(r.frame(4, &sample(10)));
        r.console(5, "error SECRET");
        r.network(6, "POST https://example.org/api?token=SECRET 500");
        for _ in 0..3 {
            r.action(
                7,
                &json!({"action":"fill","target":"#email","value":"SECRET"}),
            );
        }
        r.action(8, &json!({"action":"press","key":"SECRET"}));
        r.action(
            9,
            &json!({"action":"click","target":"#bad, SECRET","x":20,"y":40}),
        );
        r.action(10, &json!({"action":"press","key":"Enter"}));
        let files = r.export(100);
        assert_eq!(files.len(), 4);
        for (_, bytes) in &files[1..3] {
            assert!(!std::str::from_utf8(bytes).unwrap().contains("SECRET"));
        }
        let data: Value = serde_json::from_slice(&files[1].1).unwrap();
        assert_eq!(data["start"], "https://example.org/app");
        let events = data["events"].as_array().unwrap();
        assert_eq!(events.len(), 5);
        assert_eq!(r.steps(), 3);
        assert_eq!(events[0]["level"], "error");
        assert_eq!(events[1]["status"], 500);
        assert_eq!(events[2]["variable"], "GINKA_INPUT_1");
        assert!(events[3]["target"].is_null());
        assert_eq!(events[4]["key"], "Enter");
    }

    #[test]
    fn fixed_size_samples_and_preview_follow_the_clock() {
        let mut r = Recording::default();
        assert!(r.export(30).is_empty());
        assert!(!r.frame(0, "bad"));
        assert!(r.frame(80, &sample(10)));
        assert!(!r.frame(125, &sample(20)));
        assert!(r.frame(150, &sample(10)));
        assert_eq!(r.frames.len(), 1);
        let mut next = STANDARD.decode(sample(10)).unwrap();
        next[3] = 225;
        assert!(r.frame(275, &STANDARD.encode(&next)));
        assert_ne!(r.preview(274), Some(next.as_slice()));
        assert_eq!(r.preview(275), Some(next.as_slice()));
        let movie = &r.export(420)[0].1;
        assert_eq!(&movie[4..8], b"ftyp");
        let i = movie.windows(4).position(|b| b == b"stts").unwrap();
        assert_eq!(
            &movie[i + 4..i + 28],
            &[0u32, 2, 1, 275, 1, 145]
                .into_iter()
                .flat_map(u32::to_be_bytes)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn page_cannot_override_native_viewport() {
        let mut r = Recording::default();
        r.action(0, &json!({"action":"viewport","width":719,"height":629}));
        r.set_viewport((0, 0));
        r.set_viewport((719, 640));
        r.set_viewport((700, 500));
        assert_eq!(r.viewport, Some([719, 640]));
        assert_eq!(r.steps(), 0);
    }

    #[test]
    fn overflow_is_marked_and_cannot_silently_pass() {
        assert!(Recording::new("file:///tmp/page").is_none());
        let mut r = Recording::default();
        for i in 0..1100 {
            r.console(i, "warning");
        }
        assert_eq!(r.events.len(), 1000);
        assert!(r.truncated);
        assert!(selector("html:nth-of-type(1)>div:nth-of-type(2)"));
        assert!(selector("[data-testid=\"save\"]"));
        assert!(!selector("text=untrusted"));
    }
}
