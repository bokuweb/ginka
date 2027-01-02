//! What the settings page's MCP server form turns its text into.

use ginka_protocol::model::{ApiKey, McpTarget};

/// Whether the text is the address of a server rather than a command.
pub fn is_url(text: &str) -> bool {
    let text = text.trim();
    text.starts_with("http://") || text.starts_with("https://")
}

/// The header a key goes into. What is typed as `Name: value` is a header as
/// it stands; anything else is a bearer token.
pub fn header(key: &str) -> Option<(String, ApiKey)> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let name = |name: &str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    };
    Some(match key.split_once(':') {
        Some((header, value)) if name(header) => (header.to_string(), ApiKey::new(value.trim())),
        _ => {
            let token = key.strip_prefix("Bearer ").unwrap_or(key).trim();
            (
                "Authorization".to_string(),
                ApiKey::new(format!("Bearer {token}")),
            )
        }
    })
}

/// A URL when the text is one, with the key it wants if any, otherwise a
/// command line split the way a shell would — quotes keep an argument with
/// spaces in one piece.
pub fn target(text: &str, key: &str) -> McpTarget {
    let text = text.trim();
    if is_url(text) {
        return McpTarget::Url {
            url: text.to_string(),
            headers: header(key).into_iter().collect(),
        };
    }
    let mut words = shlex::split(text).unwrap_or_default().into_iter();
    McpTarget::Command {
        program: words.next().unwrap_or_default(),
        args: words.collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_a_bearer_token_unless_it_names_its_header() {
        for (typed, name, value) in [
            (" sk-1 ", "Authorization", "Bearer sk-1"),
            ("Bearer sk-1", "Authorization", "Bearer sk-1"),
            ("Authorization: Basic abc=", "Authorization", "Basic abc="),
            ("X-Api-Key:sk:1", "X-Api-Key", "sk:1"),
        ] {
            let (header, key) = header(typed).unwrap();
            assert_eq!((header.as_str(), key.reveal()), (name, value), "{typed}");
        }
        assert!(header("  ").is_none());
    }

    #[test]
    fn a_url_or_a_command_line_with_its_quotes_kept() {
        assert_eq!(
            target(" https://docs.example/mcp ", ""),
            McpTarget::Url {
                url: "https://docs.example/mcp".into(),
                headers: Default::default(),
            }
        );
        assert_eq!(
            target(r#"npx -y "my server" --flag"#, ""),
            McpTarget::Command {
                program: "npx".into(),
                args: vec!["-y".into(), "my server".into(), "--flag".into()],
            }
        );
        assert_eq!(
            target("", ""),
            McpTarget::Command {
                program: String::new(),
                args: Vec::new()
            },
            "empty is left for the daemon to refuse with its reason"
        );
    }
}
