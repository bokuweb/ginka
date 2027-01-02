//! The MCP servers an agent is configured with — MonoCode's Settings → MCP.
//!
//! An agent started by Ginka gets the servers in Ginka's settings
//! (`crate::tools`) on top of whatever its vendor's configuration names; this
//! module lists both, so a reader can see the whole set without opening four
//! files, and says how each is changed. Nothing here writes a vendor's
//! configuration: that is asked of the vendor's CLI.
//!
//! - Claude Code: `mcpServers` in `~/.claude.json` (every project), the same
//!   key under `projects.<path>` there (one project, "local"), and a
//!   repository's `.mcp.json` (checked in, "project").
//! - Codex: `[mcp_servers.<name>]` tables in `~/.codex/config.toml`. Only
//!   the table names and their `command` are read, line by line, so no TOML
//!   parser is linked for two keys.

use crate::tools::{McpServerSettings, ToolSettings};
use ginka_protocol::model::{EVERY_AGENT, McpScope, McpServerEntry, McpServerSpec, McpTarget};
use serde_json::Value;
use std::path::Path;

/// Every MCP server the agent CLIs under `home` are configured with, and
/// those a repository at `project` adds. Unreadable or missing files are
/// skipped: a vendor never installed has nothing configured.
pub fn discover(home: &Path, project: Option<&Path>) -> Vec<McpServerEntry> {
    let mut found = Vec::new();
    if let Some(config) = read_json(&home.join(".claude.json")) {
        claude_servers(&config["mcpServers"], McpScope::User, &mut found);
        if let Some(project) = project
            && let Some(projects) = config["projects"].as_object()
        {
            let key = project.to_string_lossy();
            if let Some(entry) = projects.get(key.as_ref()) {
                claude_servers(&entry["mcpServers"], McpScope::Local, &mut found);
            }
        }
    }
    if let Some(project) = project
        && let Some(config) = read_json(&project.join(".mcp.json"))
    {
        claude_servers(&config["mcpServers"], McpScope::Project, &mut found);
    }
    if let Ok(text) = std::fs::read_to_string(home.join(".codex").join("config.toml")) {
        found.extend(codex_servers(&text));
    }
    found
}

/// The servers in Ginka's own settings, which every agent is handed.
pub fn for_every_agent(settings: &ToolSettings) -> Vec<McpServerEntry> {
    settings
        .servers
        .iter()
        .map(|(name, server)| McpServerEntry {
            name: name.clone(),
            provider: EVERY_AGENT.into(),
            scope: McpScope::User,
            target: Some(match server {
                McpServerSettings::Stdio { command, .. } => command.clone(),
                McpServerSettings::Http { url, .. } => redact(url),
            }),
        })
        .collect()
}

/// Put `spec` into Ginka's settings, for every agent started from now on.
///
/// Refuses what [`add_args`] does, a name that is taken or Ginka's own, and a header that could not be sent.
pub fn add_for_every_agent(
    settings: &mut ToolSettings,
    spec: &McpServerSpec,
) -> Result<(), String> {
    check_name(&spec.name)?;
    // Codex is told of it in a dotted path.
    if spec.name.contains('.') {
        return Err(format!("{:?} is not a plain server name", spec.name));
    }
    // Theirs takes the place of zvec-grep's, which Ginka only finds for them.
    if spec.name == "ginka" {
        return Err("ginka is the name of Ginka's own server".into());
    }
    if spec.scope != McpScope::User {
        return Err("a server for every agent is for every project too".into());
    }
    if settings.servers.contains_key(&spec.name) {
        return Err(format!("there is already a server called {}", spec.name));
    }
    let server = match &spec.target {
        McpTarget::Command { program, args } => {
            check_program(program)?;
            McpServerSettings::Stdio {
                command: program.clone(),
                args: args.clone(),
                env: Default::default(),
            }
        }
        McpTarget::Url { url, headers } => {
            check_url(url)?;
            for (name, value) in headers {
                check_header(name, value.reveal())?;
            }
            McpServerSettings::Http {
                url: url.clone(),
                headers: headers
                    .iter()
                    .map(|(name, value)| (name.clone(), value.reveal().to_string()))
                    .collect(),
            }
        }
    };
    settings.servers.insert(spec.name.clone(), server);
    Ok(())
}

/// Take `name` out of Ginka's settings.
pub fn remove_for_every_agent(settings: &mut ToolSettings, name: &str) -> Result<(), String> {
    match settings.servers.remove(name) {
        Some(_) => Ok(()),
        None => Err(format!("there is no server called {name}")),
    }
}

/// A server address with whatever could be a credential taken out: the
/// user information before `@`, the query and the fragment. Servers are
/// often addressed with a key in the URL, and this list reaches agents over
/// MCP. A command is returned as it is — its arguments were never read.
pub fn redact(target: &str) -> String {
    let Some((scheme, rest)) = target.split_once("://") else {
        return target.to_string();
    };
    let (rest, fragment) = match rest.split_once('#') {
        Some((rest, _)) => (rest, "#…"),
        None => (rest, ""),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((rest, _)) => (rest, "?…"),
        None => (rest, ""),
    };
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let authority = match authority.rsplit_once('@') {
        Some((_, host)) => format!("…@{host}"),
        None => authority.to_string(),
    };
    format!("{scheme}://{authority}{path}{query}{fragment}")
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn claude_servers(servers: &Value, scope: McpScope, found: &mut Vec<McpServerEntry>) {
    let Some(servers) = servers.as_object() else {
        return;
    };
    for (name, server) in servers {
        let target = server["command"]
            .as_str()
            .or_else(|| server["url"].as_str())
            .map(redact);
        found.push(McpServerEntry {
            name: name.clone(),
            provider: "claude".into(),
            scope,
            target,
        });
    }
}

/// The `[mcp_servers.<name>]` tables in a Codex `config.toml`, with each
/// one's `command` (or `url`) when it is a plain string on its own line.
pub fn codex_servers(text: &str) -> Vec<McpServerEntry> {
    let mut found: Vec<McpServerEntry> = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            current = None;
            let header = line.trim_start_matches('[').trim_end_matches(']').trim();
            // A server's own table, not one nested under it (`.env`).
            if let Some(name) = header.strip_prefix("mcp_servers.")
                && !name.contains('.')
            {
                let name = name.trim_matches('"').to_string();
                found.push(McpServerEntry {
                    name,
                    provider: "codex".into(),
                    scope: McpScope::User,
                    target: None,
                });
                current = Some(found.len() - 1);
            }
            continue;
        }
        let Some(index) = current else {
            continue;
        };
        if let Some((key, value)) = line.split_once('=')
            && matches!(key.trim(), "command" | "url")
            && found[index].target.is_none()
        {
            let value = value.trim();
            if let Some(text) = value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
            {
                found[index].target = Some(redact(text));
            }
        }
    }
    found
}

/// The vendor CLI invocation that adds `spec` to its own configuration:
/// `claude mcp add` or `codex mcp add`, so each vendor's file format stays
/// the vendor's business. Environment variables are never passed — they are
/// where tokens go, and those belong to the vendor's own prompt.
///
/// Refuses a name that is not plain, a scope Codex does not have (it keeps
/// servers per user only), and an empty command or a non-HTTP(S) URL.
pub fn add_args(spec: &McpServerSpec) -> Result<Vec<String>, String> {
    check_name(&spec.name)?;
    let mut args: Vec<String> = vec!["mcp".into(), "add".into()];
    match spec.provider.as_str() {
        "claude" => {
            args.extend(["--scope".into(), scope_word(spec.scope).into()]);
            match &spec.target {
                McpTarget::Url { url, headers } => {
                    check_url(url)?;
                    check_no_headers(headers)?;
                    args.extend([
                        "--transport".into(),
                        "http".into(),
                        spec.name.clone(),
                        url.clone(),
                    ]);
                }
                McpTarget::Command {
                    program,
                    args: rest,
                } => {
                    check_program(program)?;
                    args.extend([spec.name.clone(), "--".into(), program.clone()]);
                    args.extend(rest.iter().cloned());
                }
            }
        }
        "codex" => {
            if spec.scope != McpScope::User {
                return Err("Codex keeps MCP servers per user only".into());
            }
            args.push(spec.name.clone());
            match &spec.target {
                McpTarget::Url { url, headers } => {
                    check_url(url)?;
                    check_no_headers(headers)?;
                    args.extend(["--url".into(), url.clone()]);
                }
                McpTarget::Command {
                    program,
                    args: rest,
                } => {
                    check_program(program)?;
                    args.extend(["--".into(), program.clone()]);
                    args.extend(rest.iter().cloned());
                }
            }
        }
        other => return Err(format!("{other} has no MCP configuration Ginka can write")),
    }
    Ok(args)
}

/// The vendor CLI invocation that removes `name` from `provider`'s
/// configuration, from `scope` when given (Claude Code otherwise removes it
/// from wherever it is).
pub fn remove_args(
    provider: &str,
    name: &str,
    scope: Option<McpScope>,
) -> Result<Vec<String>, String> {
    check_name(name)?;
    let mut args: Vec<String> = vec!["mcp".into(), "remove".into()];
    match provider {
        "claude" => {
            if let Some(scope) = scope {
                args.extend(["--scope".into(), scope_word(scope).into()]);
            }
        }
        "codex" => {
            if scope.is_some_and(|scope| scope != McpScope::User) {
                return Err("Codex keeps MCP servers per user only".into());
            }
        }
        other => return Err(format!("{other} has no MCP configuration Ginka can write")),
    }
    args.push(name.to_string());
    Ok(args)
}

fn scope_word(scope: McpScope) -> &'static str {
    match scope {
        McpScope::User => "user",
        McpScope::Project => "project",
        McpScope::Local => "local",
    }
}

fn check_name(name: &str) -> Result<(), String> {
    let plain = !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if plain {
        Ok(())
    } else {
        Err(format!("{name:?} is not a plain server name"))
    }
}

fn check_program(program: &str) -> Result<(), String> {
    if program.trim().is_empty() {
        Err("an MCP server needs a command to run".into())
    } else {
        Ok(())
    }
}

fn check_url(url: &str) -> Result<(), String> {
    match url::Url::parse(url) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(()),
        _ => Err(format!("{:?} is not an HTTP address", redact(url))),
    }
}

/// A CLI takes a header as an argument, and every user of the machine can
/// read those.
fn check_no_headers<T>(headers: &std::collections::BTreeMap<String, T>) -> Result<(), String> {
    if headers.is_empty() {
        Ok(())
    } else {
        Err(
            "a key can only be given to a server for every agent; set this one with the \
             agent's own CLI"
                .into(),
        )
    }
}

/// The value is never in the answer.
fn check_header(name: &str, value: &str) -> Result<(), String> {
    let token = |c: u8| c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c);
    if name.is_empty() || !name.bytes().all(token) {
        return Err(format!("{name:?} is not the name of a header"));
    }
    let sendable = value.bytes().all(|byte| matches!(byte, b' '..=b'~'));
    if value.trim().is_empty() || !sendable {
        return Err(format!(
            "what was given for {name} cannot be sent in a header"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_url_never_carries_its_credentials_out() {
        assert_eq!(
            redact("https://mcp.example/sse?apiKey=s3cret&x=1"),
            "https://mcp.example/sse?…"
        );
        assert_eq!(
            redact("https://me:pw@mcp.example/mcp"),
            "https://…@mcp.example/mcp"
        );
        assert_eq!(
            redact("https://mcp.example/mcp#token=abc"),
            "https://mcp.example/mcp#…"
        );
        assert_eq!(redact("https://mcp.example/mcp"), "https://mcp.example/mcp");
        assert_eq!(redact("npx"), "npx", "a command is not a URL");

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".claude.json"),
            r#"{"mcpServers": {"x": {"url": "https://u:p@h.example/mcp?key=k"}}}"#,
        )
        .unwrap();
        let found = discover(dir.path(), None);
        assert_eq!(
            found[0].target.as_deref(),
            Some("https://…@h.example/mcp?…")
        );
    }

    fn spec(provider: &str, scope: McpScope, target: McpTarget) -> McpServerSpec {
        McpServerSpec {
            name: "docs".into(),
            provider: provider.into(),
            scope,
            target,
        }
    }

    #[test]
    fn adding_speaks_each_vendors_own_command_line() {
        let command = McpTarget::Command {
            program: "npx".into(),
            args: vec!["-y".into(), "docs-mcp".into()],
        };
        assert_eq!(
            add_args(&spec("claude", McpScope::Project, command.clone())).unwrap(),
            [
                "mcp", "add", "--scope", "project", "docs", "--", "npx", "-y", "docs-mcp"
            ]
        );
        assert_eq!(
            add_args(&spec(
                "claude",
                McpScope::User,
                McpTarget::Url {
                    url: "https://docs.example/mcp".into(),
                    headers: Default::default(),
                }
            ))
            .unwrap(),
            [
                "mcp",
                "add",
                "--scope",
                "user",
                "--transport",
                "http",
                "docs",
                "https://docs.example/mcp"
            ]
        );
        assert_eq!(
            add_args(&spec("codex", McpScope::User, command)).unwrap(),
            ["mcp", "add", "docs", "--", "npx", "-y", "docs-mcp"]
        );
        assert_eq!(
            add_args(&spec(
                "codex",
                McpScope::User,
                McpTarget::Url {
                    url: "https://docs.example/mcp".into(),
                    headers: Default::default(),
                }
            ))
            .unwrap(),
            ["mcp", "add", "docs", "--url", "https://docs.example/mcp"]
        );
    }

    #[test]
    fn a_server_for_every_agent_is_kept_in_ginkas_settings() {
        use ginka_protocol::model::ApiKey;
        let url = |headers: &[(&str, &str)]| McpTarget::Url {
            url: "https://docs.example/mcp?key=k".into(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), ApiKey::new(*value)))
                .collect(),
        };
        let mut settings = ToolSettings::default();
        let key = [("Authorization", "Bearer s3cret")];
        add_for_every_agent(&mut settings, &spec("all", McpScope::User, url(&key))).unwrap();
        let mut command = spec(
            "all",
            McpScope::User,
            McpTarget::Command {
                program: "npx".into(),
                args: vec!["near".into()],
            },
        );
        command.name = "near".into();
        add_for_every_agent(&mut settings, &command).unwrap();
        assert_eq!(
            serde_json::to_value(&settings.servers).unwrap(),
            serde_json::json!({
                "docs": {"url": "https://docs.example/mcp?key=k",
                    "headers": {"Authorization": "Bearer s3cret"}},
                "near": {"command": "npx", "args": ["near"], "env": {}},
            })
        );
        assert_eq!(
            names(&for_every_agent(&settings)),
            [("docs", "https://docs.example/mcp?…"), ("near", "npx")].map(|(name, target)| (
                "all".to_string(),
                name.to_string(),
                McpScope::User,
                Some(target.to_string())
            ))
        );

        let before = settings.clone();
        for (name, scope, target) in [
            ("docs", McpScope::User, url(&[])),
            ("ginka", McpScope::User, url(&[])),
            ("a.b", McpScope::User, url(&[])),
            ("new", McpScope::Project, url(&[])),
            ("new", McpScope::User, url(&[("Not a name", "v")])),
            ("new", McpScope::User, url(&[("X-Key", "s3cret\r\nX: y")])),
            ("new", McpScope::User, url(&[("X-Key", " ")])),
        ] {
            let mut refused = spec("all", scope, target);
            refused.name = name.into();
            let why = add_for_every_agent(&mut settings, &refused).unwrap_err();
            assert!(!why.contains("s3cret"), "{why}");
        }
        assert_eq!(settings, before);

        remove_for_every_agent(&mut settings, "docs").unwrap();
        assert!(remove_for_every_agent(&mut settings, "docs").is_err());
        assert_eq!(settings.servers.len(), 1);
    }

    #[test]
    fn a_key_is_not_put_on_a_vendors_command_line() {
        for provider in ["claude", "codex"] {
            let key = ginka_protocol::model::ApiKey::new("s3cret");
            let target = McpTarget::Url {
                url: "https://docs.example/mcp".into(),
                headers: [("X-Key".to_string(), key)].into(),
            };
            let why = add_args(&spec(provider, McpScope::User, target)).unwrap_err();
            assert!(why.contains("every agent"), "{why}");
        }
    }

    #[test]
    fn what_a_vendor_cannot_hold_or_a_name_that_is_not_plain_is_refused() {
        let command = McpTarget::Command {
            program: "x".into(),
            args: Vec::new(),
        };
        assert!(add_args(&spec("codex", McpScope::Project, command.clone())).is_err());
        assert!(add_args(&spec("gemini", McpScope::User, command.clone())).is_err());
        let mut bad = spec("claude", McpScope::User, command);
        bad.name = "--scope".into();
        assert!(add_args(&bad).is_err());
        assert!(
            add_args(&spec(
                "claude",
                McpScope::User,
                McpTarget::Url {
                    url: "file:///etc/passwd".into(),
                    headers: Default::default(),
                }
            ))
            .is_err()
        );
        assert!(
            add_args(&spec(
                "claude",
                McpScope::User,
                McpTarget::Command {
                    program: " ".into(),
                    args: Vec::new()
                }
            ))
            .is_err()
        );
    }

    #[test]
    fn removing_names_the_scope_only_where_the_vendor_has_one() {
        assert_eq!(
            remove_args("claude", "docs", Some(McpScope::Local)).unwrap(),
            ["mcp", "remove", "--scope", "local", "docs"]
        );
        assert_eq!(
            remove_args("claude", "docs", None).unwrap(),
            ["mcp", "remove", "docs"]
        );
        assert_eq!(
            remove_args("codex", "docs", Some(McpScope::User)).unwrap(),
            ["mcp", "remove", "docs"]
        );
        assert!(remove_args("codex", "docs", Some(McpScope::Project)).is_err());
        assert!(remove_args("claude", "-rf", None).is_err());
    }

    use super::*;

    fn names(found: &[McpServerEntry]) -> Vec<(String, String, McpScope, Option<String>)> {
        found
            .iter()
            .map(|entry| {
                (
                    entry.provider.clone(),
                    entry.name.clone(),
                    entry.scope,
                    entry.target.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn every_vendor_file_and_scope_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("repo");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            serde_json::json!({
                "mcpServers": {"github": {"type": "http", "url": "https://api.example/mcp"}},
                "projects": {
                    project.to_string_lossy(): {"mcpServers": {"db": {"command": "pg-mcp"}}},
                    "/somewhere/else": {"mcpServers": {"other": {"command": "x"}}}
                }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            project.join(".mcp.json"),
            r#"{"mcpServers": {"playwright": {"command": "npx", "args": ["@playwright/mcp"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt-5\"\n\n[mcp_servers.sentry]\ncommand = \"sentry-mcp\"\nargs = [\"--stdio\"]\n\n[mcp_servers.sentry.env]\nTOKEN = \"secret\"\n\n[mcp_servers.\"docs\"]\nurl = \"https://docs.example/mcp\"\n",
        )
        .unwrap();

        let found = discover(&home, Some(&project));
        assert_eq!(
            names(&found),
            vec![
                (
                    "claude".into(),
                    "github".into(),
                    McpScope::User,
                    Some("https://api.example/mcp".into())
                ),
                (
                    "claude".into(),
                    "db".into(),
                    McpScope::Local,
                    Some("pg-mcp".into())
                ),
                (
                    "claude".into(),
                    "playwright".into(),
                    McpScope::Project,
                    Some("npx".into())
                ),
                (
                    "codex".into(),
                    "sentry".into(),
                    McpScope::User,
                    Some("sentry-mcp".into())
                ),
                (
                    "codex".into(),
                    "docs".into(),
                    McpScope::User,
                    Some("https://docs.example/mcp".into())
                ),
            ]
        );
        assert!(
            !format!("{found:?}").contains("secret"),
            "an environment table's values are never read"
        );
    }

    #[test]
    fn nothing_configured_is_an_empty_list_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(discover(dir.path(), Some(dir.path())).is_empty());
        std::fs::write(dir.path().join(".claude.json"), "not json").unwrap();
        assert!(discover(dir.path(), None).is_empty());
    }
}
