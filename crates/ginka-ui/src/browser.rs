//! Browser address and presentation decisions that do not need a native view.

/// Resolve address-bar input into a URL without treating local development
/// hosts as search terms.
pub fn resolve_address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(url) = url::Url::parse(input)
        && matches!(url.scheme(), "http" | "https" | "file" | "about")
    {
        return Some(url.to_string());
    }
    if input.starts_with("localhost")
        || input.starts_with("127.0.0.1")
        || input.starts_with("[::1]")
    {
        return Some(format!("http://{input}"));
    }
    if !input.chars().any(char::is_whitespace) && input.contains('.') {
        return Some(format!("https://{input}"));
    }
    let mut url = url::Url::parse("https://www.google.com/search").expect("static search URL");
    url.query_pairs_mut().append_pair("q", input);
    Some(url.to_string())
}

/// Add an inspected-element bundle without replacing the instruction already
/// being written.
pub fn append_context(draft: &str, context: &str) -> String {
    match (draft.trim(), context.trim()) {
        ("", context) => context.to_string(),
        (draft, "") => draft.to_string(),
        (draft, context) => format!("{draft}\n\n{context}"),
    }
}

/// The script that finds `query` in the page — the next match, or the one
/// before it with `backwards` — wrapping around, ignoring case. The query is
/// passed as a JSON string, so nothing typed can end the call early; `None`
/// for an empty query, which finds nothing worth a round trip.
pub fn find_script(query: &str, backwards: bool) -> Option<String> {
    if query.trim().is_empty() {
        return None;
    }
    let literal = serde_json::Value::String(query.to_string()).to_string();
    Some(format!("window.find({literal}, false, {backwards}, true)"))
}

/// The address an agent may open for what it gave: a web page. Files on this
/// computer and the schemes that run code are not pages to browse to.
pub fn agent_address(input: &str) -> Result<String, String> {
    let refused = || format!("{input} is not a web address");
    let input = input.trim();
    // Without a scheme spelled out, `localhost:3000` would parse as one.
    let url = if input.contains("://") {
        input.to_string()
    } else {
        format!("http://{input}")
    };
    let url = url::Url::parse(&url).map_err(|_| refused())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in a browser URL are not supported".into());
    }
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(refused());
    }
    Ok(url.to_string())
}

/// The sizes a page can be shown at besides the panel's own: a name's locale
/// key, and width and height in CSS pixels.
pub const VIEWPORTS: [(&str, (u32, u32)); 5] = [
    ("surface.browser.viewport.small_phone", (360, 780)),
    ("surface.browser.viewport.phone", (390, 844)),
    ("surface.browser.viewport.tablet", (820, 1180)),
    ("surface.browser.viewport.laptop", (1280, 800)),
    ("surface.browser.viewport.desktop", (1920, 1080)),
];

/// A size asked for, kept within what a page can sensibly be shown at.
pub fn viewport(size: (u32, u32)) -> (u32, u32) {
    (size.0.clamp(200, 3840), size.1.clamp(200, 3840))
}

const AGENT_SCRIPT: &str = include_str!("browser_agent.js");

/// The script that does `action` in the page and answers as `call`, with what
/// is on the page afterwards if `reads`. `post` is the statement that sends
/// the page's `reply` to the window.
pub fn agent_script(
    action: &ginka_protocol::model::BrowserAction,
    call: &str,
    reads: bool,
    post: &str,
) -> String {
    use ginka_protocol::model::BrowserAction;
    // The expression goes into the script as it is, not through `eval`,
    // which many pages forbid.
    let (action, expression) = match action {
        BrowserAction::Evaluate { script } => (
            serde_json::json!({"action": "evaluate"}),
            script.trim().trim_end_matches(';'),
        ),
        other => (serde_json::to_value(other).unwrap_or_default(), "null"),
    };
    // One pass, so nothing in an action is taken for a name to fill in.
    let mut script = String::with_capacity(AGENT_SCRIPT.len() + 256);
    let mut rest = AGENT_SCRIPT;
    while let Some(at) = rest.find("__") {
        script.push_str(&rest[..at]);
        rest = &rest[at..];
        let (name, value) = [
            ("__ACTION__", action.to_string()),
            ("__CALL__", serde_json::Value::from(call).to_string()),
            ("__READS__", reads.to_string()),
            // On lines of its own, so a trailing comment ends there.
            ("__SCRIPT__", format!("\n{expression}\n")),
            ("__POST__", post.to_string()),
        ]
        .into_iter()
        .find(|(name, _)| rest.starts_with(name))
        .unwrap_or(("__", "__".to_string()));
        script.push_str(&value);
        rest = &rest[name.len()..];
    }
    script + rest
}

/// What the page answered an [`agent_script`] with.
#[derive(Debug, serde::Deserialize)]
pub struct AgentReply {
    kind: String,
    /// The call it answers.
    pub call: String,
    #[serde(default)]
    page: Option<ginka_protocol::model::BrowserPage>,
    #[serde(default)]
    error: Option<String>,
}

impl AgentReply {
    /// The reply in a message from the page, if it is one. The page is
    /// untrusted and can post what it likes, so its size is held here too.
    pub fn read(message: &str) -> Option<Self> {
        let reply: Self = serde_json::from_str(message).ok()?;
        (reply.kind == "ginka-agent").then_some(reply)
    }

    /// The page, or why it could not be done.
    pub fn outcome(self) -> Result<ginka_protocol::model::BrowserPage, String> {
        let cut = |text: String, most: usize| text.chars().take(most).collect::<String>();
        if let Some(error) = self.error {
            return Err(cut(error, 2_000));
        }
        let page = self.page.ok_or("the page gave no answer")?;
        Ok(ginka_protocol::model::BrowserPage {
            images: Vec::new(),
            url: cut(page.url, 4_096),
            title: cut(page.title, 512),
            text: cut(page.text, 32_000),
            value: page.value.map(|value| cut(value, 20_000)),
            ..page
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_web_page_cannot_supply_native_screenshots() {
        let reply = super::AgentReply::read(r#"{"kind":"ginka-agent","call":"9","page":{"images":[{"media_type":"image/png","data_base64":"abcd"}]}}"#).unwrap();
        assert!(reply.outcome().unwrap().images.is_empty());
    }

    use ginka_protocol::model::BrowserAction;

    #[test]
    fn an_agent_opens_web_pages_and_nothing_else() {
        let open = |input: &str| super::agent_address(input);
        assert_eq!(
            open("localhost:3000/a?b").unwrap(),
            "http://localhost:3000/a?b"
        );
        assert_eq!(open("127.0.0.1:8080").unwrap(), "http://127.0.0.1:8080/");
        assert_eq!(
            open(" https://example.com ").unwrap(),
            "https://example.com/"
        );
        for input in [
            "file:///etc/passwd",
            "https://name:password@example.com",
            "javascript:alert(1)",
            "data:text/html,x",
            "",
            "two words",
        ] {
            assert!(open(input).is_err(), "{input}");
        }
    }

    #[test]
    fn the_page_script_carries_the_action_and_answers_the_call() {
        let script = super::agent_script(
            &BrowserAction::Type {
                target: "1".into(),
                text: "__POST__\"; alert(1)".into(),
                submit: true,
            },
            "c-1",
            false,
            "send(reply)",
        );
        assert!(
            script.contains(r#""text":"__POST__\"; alert(1)""#),
            "{script}"
        );
        assert!(script.contains(r#"call: "c-1""#));
        assert!(script.contains("  send(reply);"));
        assert!(script.contains("window.__ginkaRefs = refs"));
        assert!(!script.contains("__SCRIPT__") && !script.contains("__READS__"));

        let script = super::agent_script(
            &BrowserAction::Evaluate {
                script: "1 + 1; // two".into(),
            },
            "c-2",
            false,
            "",
        );
        assert!(script.contains("await (\n1 + 1; // two\n)"), "{script}");
    }

    #[test]
    fn a_page_can_neither_pass_for_a_reply_nor_flood_with_one() {
        assert!(super::AgentReply::read("hello").is_none());
        assert!(super::AgentReply::read(r#"{"kind":"other","call":"1"}"#).is_none());
        let long = "x".repeat(100_000);
        let reply = super::AgentReply::read(&format!(
            r#"{{"kind":"ginka-agent","call":"1","page":{{"url":"u","text":"{long}"}}}}"#
        ))
        .unwrap();
        assert_eq!(reply.outcome().unwrap().text.len(), 32_000);
        let reply = super::AgentReply::read(r#"{"kind":"ginka-agent","call":"1","error":"no"}"#);
        assert_eq!(reply.unwrap().outcome(), Err("no".to_string()));
    }

    #[test]
    fn a_search_is_a_find_call_nothing_typed_can_break_out_of() {
        assert_eq!(
            find_script("needle", false).as_deref(),
            Some(r#"window.find("needle", false, false, true)"#)
        );
        assert_eq!(
            find_script("back", true).as_deref(),
            Some(r#"window.find("back", false, true, true)"#)
        );
        let hostile = find_script("\"); alert(1); (\"", false).unwrap();
        assert!(
            hostile.starts_with(r#"window.find("\"); alert(1); (\"""#),
            "{hostile}"
        );
        assert_eq!(hostile.matches("window.find(").count(), 1);
        assert_eq!(find_script("  ", false), None);
    }
    use super::*;

    #[test]
    fn explicit_and_local_urls_navigate_without_becoming_searches() {
        assert_eq!(
            resolve_address("https://example.com/docs"),
            Some("https://example.com/docs".into())
        );
        assert_eq!(
            resolve_address("localhost:5173"),
            Some("http://localhost:5173".into())
        );
        assert_eq!(
            resolve_address("example.com"),
            Some("https://example.com".into())
        );
    }

    #[test]
    fn words_search_and_blank_input_does_nothing() {
        assert!(
            resolve_address("design system spacing")
                .unwrap()
                .contains("q=design+system+spacing")
        );
        assert_eq!(resolve_address("  "), None);
    }

    #[test]
    fn inspected_context_is_appended_without_losing_the_current_instruction() {
        assert_eq!(
            append_context("Increase the spacing", "## Design feedback"),
            "Increase the spacing\n\n## Design feedback"
        );
        assert_eq!(append_context("", "context"), "context");
    }
}
