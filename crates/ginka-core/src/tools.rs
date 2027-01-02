//! The MCP servers an agent is told about when it starts.
//!
//! Rule 3 says an agent can do whatever a person can, and `ginka mcp` is how:
//! a bridge that turns tool calls into daemon requests. A bridge the user has
//! to register by hand in every vendor's own config is one that most sessions
//! run without, so the daemon registers it itself, per session, on the
//! command line of the agent it spawns. Every driver has a way to take an MCP
//! server that way, and none of them needs a file written into the user's
//! home for it.
//!
//! The same path carries two more things. `zvec-grep` (`zg`), when it is
//! installed and the worktree has been indexed, gives the agent semantic and
//! BM25 search over the workspace beside the exact search Ginka already
//! offers — it is a Node program with its own MCP server, and handing it to
//! the agent is the whole integration; Ginka does not link a vector database
//! (`docs/roadmap.md` §8, 2026-09-06). And anything the user lists under
//! `tools.servers` in `settings.json` goes along too, so one setting reaches
//! every agent rather than each vendor's file being kept in step by hand.
//!
//! The bridge finds the daemon through `daemon.json` in `GINKA_HOME`, so the
//! agent's command line carries a path and a directory, never the token. A
//! server reached over HTTP can need a key in a header. Everyone on the
//! machine can read a command line, so that says which variable the header is
//! in, and the agent's own environment has the value ([`header_env`]).

use crate::Paths;
use std::path::{Path, PathBuf};

/// The environment variable that says where the `ginka` command is, for a
/// daemon that cannot find it beside itself.
pub const CLI_ENV: &str = "GINKA_CLI";

/// The environment variable that tells the bridge which session it serves,
/// so a ticket it raises or a message it sends says where it came from.
pub const SESSION_ENV: &str = "GINKA_SESSION";

/// The name zvec-grep registers its server under in every agent it installs
/// into; kept so a user who ran `zg install` themselves is not given the same
/// server twice under two names.
pub const ZVEC_GREP_SERVER: &str = "zvec_grep";

/// Where `zg index` keeps a workspace's index, under the worktree root.
pub const ZVEC_GREP_INDEX_DIR: &str = ".zvec-grep";

/// Whether a worktree has the on-disk index `zg` and its MCP server consume.
pub fn is_indexed(worktree: &Path) -> bool {
    worktree.join(ZVEC_GREP_INDEX_DIR).is_dir()
}

/// One MCP server, as a driver puts it on an agent's command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    /// What the agent calls it; its tools appear as `mcp__<name>__<tool>`.
    pub name: String,
    /// How the agent reaches it.
    pub transport: McpTransport,
}

/// How an agent reaches an MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpTransport {
    /// A program the agent starts and speaks to on standard input and output.
    Stdio {
        /// The program: an absolute path for Ginka's own and `zg`, as
        /// configured for the user's.
        command: String,
        /// Arguments after `command`.
        args: Vec<String>,
        /// Extra environment for the server process, on top of what the agent
        /// inherits.
        env: Vec<(String, String)>,
    },
    /// A server that is already running, over MCP's streamable HTTP.
    Http {
        /// Its address.
        url: String,
        /// Headers sent with every request, a key among them.
        headers: Vec<(String, String)>,
    },
}

impl McpServer {
    /// A server the agent starts itself.
    pub fn stdio(
        name: impl Into<String>,
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        env: Vec<(String, String)>,
    ) -> Self {
        Self {
            name: name.into(),
            transport: McpTransport::Stdio {
                command: command.into(),
                args: args.into_iter().map(Into::into).collect(),
                env,
            },
        }
    }
}

/// Everything about MCP servers the user can set (`settings.json`, `tools`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolSettings {
    /// Give every agent Ginka's own MCP bridge. On by default: it is what
    /// lets an agent start a sibling, read a diff, or fan out.
    pub ginka: bool,
    /// Give every agent `zg`'s server where the workspace is indexed.
    pub zvec_grep: bool,
    /// The user's own servers, by name, given to every agent.
    pub servers: std::collections::BTreeMap<String, McpServerSettings>,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            ginka: true,
            zvec_grep: true,
            servers: Default::default(),
        }
    }
}

/// One server the user configured.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged, try_from = "AnyMcpServer")]
pub enum McpServerSettings {
    /// A program the agent starts.
    Stdio {
        /// Program to launch as a stdio MCP server; a bare name is looked up
        /// on the agent's `PATH`.
        command: String,
        /// Arguments after `command`; empty when omitted.
        args: Vec<String>,
        /// Extra environment for the server process; empty when omitted.
        env: std::collections::BTreeMap<String, String>,
    },
    /// A server over streamable HTTP.
    Http {
        /// An `http://` or `https://` address.
        url: String,
        /// Headers sent with every request; empty when omitted.
        headers: std::collections::BTreeMap<String, String>,
    },
}

/// A server as it can be written, before it is known to make sense.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AnyMcpServer {
    /// Not needed, but the configurations people copy from have it.
    #[serde(rename = "type")]
    kind: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    env: Option<std::collections::BTreeMap<String, String>>,
    url: Option<String>,
    headers: Option<std::collections::BTreeMap<String, String>>,
}

impl TryFrom<AnyMcpServer> for McpServerSettings {
    type Error = String;

    fn try_from(any: AnyMcpServer) -> Result<Self, String> {
        match (any.kind.as_deref(), any.command, any.url) {
            (None | Some("stdio"), Some(command), None) if any.headers.is_none() => {
                Ok(Self::Stdio {
                    command,
                    args: any.args.unwrap_or_default(),
                    env: any.env.unwrap_or_default(),
                })
            }
            (None | Some("http" | "streamable-http"), None, Some(url))
                if any.args.is_none() && any.env.is_none() =>
            {
                if !matches!(url::Url::parse(&url), Ok(url) if matches!(url.scheme(), "http" | "https"))
                {
                    return Err("an MCP server's url is an http or https address".to_string());
                }
                Ok(Self::Http {
                    url,
                    headers: any.headers.unwrap_or_default(),
                })
            }
            (Some("sse"), ..) => Err(
                "the older SSE transport of MCP is not supported, only streamable HTTP".to_string(),
            ),
            _ => Err(
                "an MCP server has a command, with args and env, or a url, with headers"
                    .to_string(),
            ),
        }
    }
}

/// Which `ginka` a daemon hands to agents.
///
/// An explicit `GINKA_CLI` wins. Otherwise the development CLI beside this
/// binary (`ginka-cli`: the app crate owns the bare name in `target/debug`,
/// see the decision log), then `ginka` on `PATH`, which is what an install
/// puts there. `None` means agents are given no bridge, and the log says so
/// once per daemon rather than once per session.
pub fn locate_cli() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(CLI_ENV) {
        return Some(PathBuf::from(path));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(format!("ginka-cli{}", std::env::consts::EXE_SUFFIX));
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    on_path("ginka")
}

/// The first `program` on `PATH` that can be run.
pub fn on_path(program: &str) -> Option<PathBuf> {
    let name = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|dir| dir.join(&name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Whether agents are given Ginka's own bridge: wanted, and there to give.
pub fn offers_bridge(settings: &ToolSettings, cli: Option<&Path>) -> bool {
    settings.ginka && cli.is_some()
}

/// The servers an agent starting in `worktree` is given.
///
/// `session` is the session the agent runs as, handed to the bridge so its
/// tickets and messages are signed. `cli` is where `ginka` is, if anywhere;
/// `zg` is where zvec-grep is. Both
/// are looked up once by the caller rather than here, so a test can say
/// what is installed without touching `PATH`. The bridge is only offered
/// when it exists, and `zg` only when the worktree has an index: a server
/// whose every answer is "run `zg index` first" is noise in the agent's tool
/// list.
pub fn servers_for(
    settings: &ToolSettings,
    paths: &Paths,
    worktree: &Path,
    session: Option<&str>,
    cli: Option<&Path>,
    zg: Option<&Path>,
) -> Vec<McpServer> {
    let mut servers = Vec::new();
    if offers_bridge(settings, cli)
        && let Some(cli) = cli
    {
        // So the bridge finds *this* daemon, whichever state directory it
        // runs against, and knows which session it speaks for.
        let env = std::iter::once((
            "GINKA_HOME".to_string(),
            paths.root().to_string_lossy().into_owned(),
        ))
        .chain(session.map(|session| (SESSION_ENV.to_string(), session.to_string())))
        .collect();
        servers.push(McpServer::stdio(
            "ginka",
            cli.to_string_lossy(),
            ["mcp"],
            env,
        ));
    }
    if settings.zvec_grep
        && let Some(zg) = zg
        && is_indexed(worktree)
        && !settings.servers.contains_key(ZVEC_GREP_SERVER)
    {
        servers.push(McpServer::stdio(
            ZVEC_GREP_SERVER,
            zg.to_string_lossy(),
            ["server", "--stdio"],
            Vec::new(),
        ));
    }
    for (name, server) in &settings.servers {
        servers.push(McpServer {
            name: name.clone(),
            transport: match server.clone() {
                McpServerSettings::Stdio { command, args, env } => McpTransport::Stdio {
                    command,
                    args,
                    env: env.into_iter().collect(),
                },
                McpServerSettings::Http { url, headers } => McpTransport::Http {
                    url,
                    headers: headers.into_iter().collect(),
                },
            },
        });
    }
    servers
}

/// What the variables are called that carry header values to an agent. As
/// tokens, which is a name agents that hide secrets from commands know.
const HEADER_ENV: &str = "GINKA_MCP_TOKEN_";

/// The environment an agent that takes servers on its command line needs
/// beside it: the value of every header, in the order [`claude_config`] and
/// [`codex_overrides`] refer to them.
pub fn header_env(servers: &[McpServer]) -> Vec<(String, String)> {
    servers
        .iter()
        .filter_map(|server| match &server.transport {
            McpTransport::Http { headers, .. } => Some(headers),
            McpTransport::Stdio { .. } => None,
        })
        .flatten()
        .enumerate()
        .map(|(number, (_, value))| (format!("{HEADER_ENV}{number}"), value.clone()))
        .collect()
}

/// The servers as Claude Code's `--mcp-config` takes them: one JSON object
/// with an `mcpServers` map, passed as a string rather than a file so the
/// daemon writes nothing into the user's home for a session.
pub fn claude_config(servers: &[McpServer]) -> String {
    let mut variables = (0..).map(|number| format!("${{{HEADER_ENV}{number}}}"));
    let map: serde_json::Map<String, serde_json::Value> = servers
        .iter()
        .map(|server| {
            let table = |entries: Vec<(String, String)>| -> serde_json::Value {
                entries
                    .into_iter()
                    .map(|(key, value)| (key, serde_json::Value::String(value)))
                    .collect::<serde_json::Map<_, _>>()
                    .into()
            };
            let entry = match &server.transport {
                McpTransport::Stdio { command, args, env } => {
                    let mut entry = serde_json::json!({"command": command, "args": args});
                    if !env.is_empty() {
                        entry["env"] = table(env.clone());
                    }
                    entry
                }
                McpTransport::Http { url, headers } => {
                    let mut entry = serde_json::json!({"type": "http", "url": url});
                    if !headers.is_empty() {
                        let names = headers.iter().map(|(name, _)| name.clone());
                        entry["headers"] = table(names.zip(&mut variables).collect());
                    }
                    entry
                }
            };
            (server.name.clone(), entry)
        })
        .collect();
    serde_json::json!({ "mcpServers": map }).to_string()
}

/// The servers as Codex's `-c key=value` overrides, one per field, which is
/// how a server is added to a session without touching `config.toml`.
pub fn codex_overrides(servers: &[McpServer]) -> Vec<String> {
    let mut variables = (0..).map(|number| format!("{HEADER_ENV}{number}"));
    let mut overrides = Vec::new();
    for server in servers {
        let prefix = format!("mcp_servers.{}", server.name);
        match &server.transport {
            McpTransport::Stdio { command, args, env } => {
                overrides.push(format!("{prefix}.command={}", toml_string(command)));
                let args: Vec<String> = args.iter().map(|arg| toml_string(arg)).collect();
                overrides.push(format!("{prefix}.args=[{}]", args.join(",")));
                if !env.is_empty() {
                    let env: Vec<String> = env
                        .iter()
                        .map(|(key, value)| format!("{key}={}", toml_string(value)))
                        .collect();
                    overrides.push(format!("{prefix}.env={{{}}}", env.join(",")));
                }
            }
            McpTransport::Http { url, headers } => {
                overrides.push(format!("{prefix}.url={}", toml_string(url)));
                if !headers.is_empty() {
                    let headers: Vec<String> = headers
                        .iter()
                        .zip(&mut variables)
                        .map(|((name, _), variable)| {
                            format!("{}={}", toml_string(name), toml_string(&variable))
                        })
                        .collect();
                    overrides.push(format!(
                        "{prefix}.env_http_headers={{{}}}",
                        headers.join(",")
                    ));
                }
            }
        }
    }
    overrides
}

/// A TOML basic string. JSON's escapes are a subset of TOML's for everything
/// a path or an argument can contain, so the JSON encoder is the one used.
fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string always serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path().join("state"));
        (dir, paths)
    }

    #[test]
    fn the_bridge_is_offered_when_the_cli_is_found_and_told_where_home_is() {
        let (dir, paths) = paths();
        let servers = servers_for(
            &ToolSettings::default(),
            &paths,
            dir.path(),
            None,
            Some(Path::new("/opt/ginka")),
            None,
        );
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "ginka");
        let env = vec![(
            "GINKA_HOME".to_string(),
            paths.root().to_string_lossy().into_owned(),
        )];
        assert_eq!(
            servers[0],
            McpServer::stdio("ginka", "/opt/ginka", ["mcp"], env)
        );
    }

    #[test]
    fn no_cli_means_no_bridge_rather_than_a_broken_one() {
        let (dir, paths) = paths();
        assert!(
            servers_for(
                &ToolSettings::default(),
                &paths,
                dir.path(),
                None,
                None,
                None
            )
            .is_empty()
        );
    }

    #[test]
    fn zvec_grep_is_offered_only_where_the_worktree_is_indexed() {
        let (dir, paths) = paths();
        let zg = Path::new("/usr/local/bin/zg");
        let settings = ToolSettings::default();
        assert!(servers_for(&settings, &paths, dir.path(), None, None, Some(zg)).is_empty());

        std::fs::create_dir(dir.path().join(ZVEC_GREP_INDEX_DIR)).unwrap();
        let servers = servers_for(&settings, &paths, dir.path(), None, None, Some(zg));
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0],
            McpServer::stdio(
                ZVEC_GREP_SERVER,
                "/usr/local/bin/zg",
                ["server", "--stdio"],
                Vec::new()
            )
        );
    }

    #[test]
    fn the_user_can_switch_either_off_and_add_their_own() {
        let (dir, paths) = paths();
        std::fs::create_dir(dir.path().join(ZVEC_GREP_INDEX_DIR)).unwrap();
        let settings: ToolSettings = serde_json::from_str(
            r#"{"ginka": false, "zvec_grep": false,
                "servers": {"docs": {"command": "npx", "args": ["-y", "docs-mcp"],
                                     "env": {"DOCS_ROOT": "/srv/docs"}}}}"#,
        )
        .unwrap();
        let servers = servers_for(
            &settings,
            &paths,
            dir.path(),
            None,
            Some(Path::new("/opt/ginka")),
            Some(Path::new("/usr/local/bin/zg")),
        );
        assert_eq!(servers.len(), 1);
        let env = vec![("DOCS_ROOT".to_string(), "/srv/docs".to_string())];
        assert_eq!(
            servers[0],
            McpServer::stdio("docs", "npx", ["-y", "docs-mcp"], env)
        );
    }

    #[test]
    fn a_zvec_grep_the_user_configured_themselves_is_not_doubled() {
        let (dir, paths) = paths();
        std::fs::create_dir(dir.path().join(ZVEC_GREP_INDEX_DIR)).unwrap();
        let settings: ToolSettings = serde_json::from_str(
            r#"{"servers": {"zvec_grep": {"command": "/home/me/zg", "args": ["server", "--stdio"]}}}"#,
        )
        .unwrap();
        let servers = servers_for(
            &settings,
            &paths,
            dir.path(),
            None,
            None,
            Some(Path::new("/usr/bin/zg")),
        );
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0],
            McpServer::stdio(
                "zvec_grep",
                "/home/me/zg",
                ["server", "--stdio"],
                Vec::new()
            )
        );
    }

    #[test]
    fn claudes_config_is_one_json_object_the_cli_can_parse() {
        let servers = vec![McpServer::stdio(
            "ginka",
            "/opt/ginka",
            ["mcp"],
            vec![("GINKA_HOME".into(), "/home/me/.ginka".into())],
        )];
        let parsed: serde_json::Value = serde_json::from_str(&claude_config(&servers)).unwrap();
        assert_eq!(parsed["mcpServers"]["ginka"]["command"], "/opt/ginka");
        assert_eq!(parsed["mcpServers"]["ginka"]["args"][0], "mcp");
        assert_eq!(
            parsed["mcpServers"]["ginka"]["env"]["GINKA_HOME"],
            "/home/me/.ginka"
        );
    }

    #[test]
    fn codexs_overrides_are_one_toml_assignment_per_field() {
        let servers = vec![McpServer::stdio(
            "zvec_grep",
            "/usr/local/bin/zg",
            ["server", "--stdio"],
            vec![("A".into(), "quote \" here".into())],
        )];
        assert_eq!(
            codex_overrides(&servers),
            [
                r#"mcp_servers.zvec_grep.command="/usr/local/bin/zg""#,
                r#"mcp_servers.zvec_grep.args=["server","--stdio"]"#,
                r#"mcp_servers.zvec_grep.env={A="quote \" here"}"#,
            ]
        );
    }

    #[test]
    fn a_header_reaches_an_agent_without_being_on_its_command_line() {
        let settings: ToolSettings = serde_json::from_str(
            r#"{"ginka": false, "servers": {
                "a": {"url": "https://a.example/mcp"},
                "b": {"type": "http", "url": "https://b.example/mcp",
                      "headers": {"Authorization": "Bearer one", "X-Team": "two"}},
                "c": {"command": "c"},
                "d": {"url": "http://127.0.0.1:1/mcp", "headers": {"X-Key": "three"}}}}"#,
        )
        .unwrap();
        let (dir, paths) = paths();
        let servers = servers_for(&settings, &paths, dir.path(), None, None, None);
        let variable = |number: usize| format!("GINKA_MCP_TOKEN_{number}");
        assert_eq!(
            header_env(&servers),
            [
                (variable(0), "Bearer one".to_string()),
                (variable(1), "two".to_string()),
                (variable(2), "three".to_string()),
            ]
        );
        let config: serde_json::Value = serde_json::from_str(&claude_config(&servers)).unwrap();
        assert_eq!(
            config["mcpServers"],
            serde_json::json!({
                "a": {"type": "http", "url": "https://a.example/mcp"},
                "b": {"type": "http", "url": "https://b.example/mcp", "headers": {
                    "Authorization": "${GINKA_MCP_TOKEN_0}", "X-Team": "${GINKA_MCP_TOKEN_1}"}},
                "c": {"command": "c", "args": []},
                "d": {"type": "http", "url": "http://127.0.0.1:1/mcp",
                    "headers": {"X-Key": "${GINKA_MCP_TOKEN_2}"}},
            })
        );
        assert_eq!(
            codex_overrides(&servers),
            [
                r#"mcp_servers.a.url="https://a.example/mcp""#,
                r#"mcp_servers.b.url="https://b.example/mcp""#,
                r#"mcp_servers.b.env_http_headers={"Authorization"="GINKA_MCP_TOKEN_0","X-Team"="GINKA_MCP_TOKEN_1"}"#,
                r#"mcp_servers.c.command="c""#,
                r#"mcp_servers.c.args=[]"#,
                r#"mcp_servers.d.url="http://127.0.0.1:1/mcp""#,
                r#"mcp_servers.d.env_http_headers={"X-Key"="GINKA_MCP_TOKEN_2"}"#,
            ]
        );
        let again = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<ToolSettings>(&again).unwrap(),
            settings
        );
    }

    #[test]
    fn a_server_that_makes_no_sense_is_refused_with_the_reason() {
        for (server, reason) in [
            (r#"{}"#, "has a command"),
            (r#"{"command": "a", "url": "https://a"}"#, "has a command"),
            (r#"{"command": "a", "headers": {}}"#, "has a command"),
            (r#"{"url": "https://a", "env": {}}"#, "has a command"),
            (r#"{"url": "a.example"}"#, "http or https"),
            (r#"{"type": "sse", "url": "https://a"}"#, "SSE"),
        ] {
            let error = serde_json::from_str::<McpServerSettings>(server).unwrap_err();
            assert!(error.to_string().contains(reason), "{server}: {error}");
        }
    }
}
