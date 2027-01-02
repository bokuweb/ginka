//! An MCP server that is reached over the network: streamable HTTP.
//!
//! Every message is a request of its own. Its answer is either that message's
//! answer or a stream of events that ends with it, with what the server asks
//! meanwhile on the way. The stream a server can send on without being asked
//! is not opened: nothing here listens for it.
//!
//! The client blocks, so each exchange has a thread of its own, as the model's
//! have. One that is given up on ends with the connection.

use serde_json::Value;
use std::io::{BufRead as _, BufReader, Read};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use url::Url;

/// How long a server may take to be reached.
const CONNECT_WITHIN: Duration = Duration::from_secs(15);
/// How long a message that wants no answer may take.
const TELL_WITHIN: Duration = Duration::from_secs(20);
/// How long the goodbye may hold up the end.
const LEAVE_WITHIN: Duration = Duration::from_secs(2);
/// The most one exchange may carry.
const MOST_BYTES: u64 = 64 * 1024 * 1024;
/// How much of a refusal is worth repeating.
const MOST_REASON: usize = 300;

/// Why a message got no answer.
pub enum Lost {
    /// This exchange failed.
    Failed(String),
    /// The server no longer knows the session.
    Forgotten,
}

/// The way to one server.
pub struct Http {
    url: Url,
    headers: Vec<(String, String)>,
    agent: ureq::Agent,
    /// The session the server opened, when it keeps any.
    session: Mutex<Option<String>>,
    /// The protocol version that was agreed on.
    version: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Http {
    /// The server at `url`, sent `headers` with every request.
    pub fn new(url: &str, headers: Vec<(String, String)>) -> Result<Self, String> {
        let url = Url::parse(url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or("its address is not an http or https one")?;
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // The headers can hold a key, which is for this address only.
            .max_redirects(0)
            .timeout_connect(Some(CONNECT_WITHIN))
            .build();
        Ok(Self {
            url,
            headers,
            agent: ureq::Agent::new_with_config(config),
            session: Mutex::new(None),
            version: Mutex::new(None),
        })
    }

    fn with_headers<B>(&self, mut request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        for (name, value) in &self.headers {
            request = request.header(name, value);
        }
        for (name, value) in [
            ("Mcp-Session-Id", &self.session),
            ("MCP-Protocol-Version", &self.version),
        ] {
            if let Some(value) = &*lock(value) {
                request = request.header(name, value);
            }
        }
        request
    }

    /// Send one message and hand on what comes back, until `heard` says that
    /// it was the last. Blocks for up to `within`.
    pub fn exchange(
        &self,
        message: &str,
        within: Duration,
        mut heard: impl FnMut(Value) -> bool,
    ) -> Result<(), Lost> {
        let had_session = lock(&self.session).is_some();
        let mut response = self
            .with_headers(self.agent.post(self.url.as_str()))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .config()
            .timeout_global(Some(within))
            .build()
            .send(message)
            .map_err(|error| Lost::Failed(format!("it could not be reached: {error}")))?;
        let status = response.status().as_u16();
        let header = |name: &str| {
            let value = response.headers().get(name)?.to_str().ok()?;
            Some(value.to_string())
        };
        if status == 404 && had_session {
            return Err(Lost::Forgotten);
        }
        if (300..400).contains(&status) {
            return Err(Lost::Failed(self.moved(header("location"))));
        }
        let session = header("mcp-session-id");
        let streamed = header("content-type")
            .is_some_and(|kind| kind.to_ascii_lowercase().starts_with("text/event-stream"));
        let mut body = response.body_mut().with_config().limit(MOST_BYTES).reader();
        if !(200..300).contains(&status) {
            return Err(Lost::Failed(refusal(status, &mut body)));
        }
        if !had_session && session.is_some() {
            *lock(&self.session) = session;
        }
        let mut hear = |text: &[u8]| -> bool {
            match serde_json::from_slice(text) {
                // Several at once, as one version of the protocol allowed.
                Ok(Value::Array(messages)) => {
                    messages
                        .into_iter()
                        // Every one is heard, also after the last.
                        .map(&mut heard)
                        .filter(|last| *last)
                        .count()
                        > 0
                }
                Ok(message) => heard(message),
                Err(_) => false,
            }
        };
        let cut = |error: std::io::Error| Lost::Failed(format!("the answer was cut off: {error}"));
        if streamed {
            for event in Events::new(body) {
                if hear(event.map_err(cut)?.as_bytes()) {
                    break;
                }
            }
        } else {
            let mut text = Vec::new();
            body.read_to_end(&mut text).map_err(cut)?;
            hear(&text);
        }
        Ok(())
    }

    /// The same for a message that wants no answer.
    pub fn tell(&self, message: &str) -> Result<(), Lost> {
        self.exchange(message, TELL_WITHIN, |_| true)
    }

    /// Say that the session is over: a server keeps it until it is told.
    pub fn leave(&self) {
        if lock(&self.session).is_some() {
            let _ = self
                .with_headers(self.agent.delete(self.url.as_str()))
                .config()
                .timeout_global(Some(LEAVE_WITHIN))
                .build()
                .call();
        }
    }

    /// Say from now on which version of the protocol is spoken.
    pub fn speak(&self, version: &str) {
        *lock(&self.version) = Some(version.to_string());
    }

    /// Where it says it is now. Not followed, and named without what could
    /// be a key in it.
    fn moved(&self, to: Option<String>) -> String {
        let to = to.and_then(|to| self.url.join(&to).ok()).map(|mut to| {
            to.set_query(None);
            to.set_fragment(None);
            let _ = to.set_username("");
            let _ = to.set_password(None);
            to
        });
        match to {
            Some(to) => format!("it has moved to {to}, which has to be put in its settings"),
            None => "it has moved, without saying where to".to_string(),
        }
    }
}

/// What a refusal comes to, in words.
fn refusal(status: u16, body: &mut impl Read) -> String {
    match status {
        401 | 403 => {
            return format!(
                "it refused the key in its headers, or wants one or a sign-in ({status})"
            );
        }
        404 => return "there is no MCP server at its address (404)".to_string(),
        405 => return "it is no MCP server over streamable HTTP (405)".to_string(),
        _ => {}
    }
    let mut text = Vec::new();
    let _ = body.take(64 * 1024).read_to_end(&mut text);
    let said = serde_json::from_slice::<Value>(&text)
        .ok()
        .and_then(|body| {
            let said = body.pointer("/error/message")?.as_str()?;
            Some(said.chars().take(MOST_REASON).collect::<String>())
        });
    match said {
        Some(said) => format!("it answered {status}: {said}"),
        None => format!("it answered {status}"),
    }
}

/// The data of each event in a stream of them.
struct Events<R> {
    lines: std::io::Split<BufReader<R>>,
}

impl<R: Read> Events<R> {
    fn new(stream: R) -> Self {
        Self {
            lines: BufReader::new(stream).split(b'\n'),
        }
    }
}

impl<R: Read> Iterator for Events<R> {
    type Item = std::io::Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut data: Option<String> = None;
        loop {
            // What the stream ends in the middle of is no event.
            let line = match self.lines.next()? {
                Ok(line) => line,
                Err(error) => return Some(Err(error)),
            };
            let line = String::from_utf8_lossy(&line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                match data.take() {
                    Some(data) => return Some(Ok(data)),
                    None => continue,
                }
            }
            let Some(more) = line.strip_prefix("data:") else {
                continue;
            };
            let more = more.strip_prefix(' ').unwrap_or(more);
            match &mut data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(more);
                }
                None => data = Some(more.to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_its_data_however_it_is_laid_out() {
        let stream = ": hello\r\n\r\nevent: message\r\nid: 1\r\ndata: {\"a\":\r\ndata: 1}\r\n\r\n\
                      data:two\n\nretry: 5\n\ndata: cut off";
        let events: Vec<String> = Events::new(stream.as_bytes()).map(Result::unwrap).collect();
        assert_eq!(events, ["{\"a\":\n1}", "two"]);
    }

    #[test]
    fn only_the_web_is_reached() {
        for url in ["file:///etc/passwd", "far", ""] {
            assert!(Http::new(url, Vec::new()).is_err(), "{url}");
        }
    }

    #[test]
    fn where_it_moved_to_is_said_without_a_key() {
        let server = Http::new("https://a.example/mcp?key=s3cret", Vec::new()).unwrap();
        let said = server.moved(Some("/mcp/?key=s3cret".to_string()));
        assert!(said.contains("https://a.example/mcp/,"), "{said}");
        assert!(!said.contains("s3cret"), "{said}");
    }
}
