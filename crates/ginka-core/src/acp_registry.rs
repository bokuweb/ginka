//! Agents from the ACP registry: listing them, and installing the ones the
//! user asks for.
//!
//! The registry (<https://agentclientprotocol.com/registry>) is a public list
//! of agents that speak ACP, each with the release to run and where to get
//! it. Nothing is read from it until the user asks, and an agent is installed
//! only by the user: no tool given to agents does it.
//!
//! What is installed goes into a directory of Ginka's own
//! (`~/.ginka/acp/<id>/<version>`), never into the user's toolchain. npm and
//! PyPI packages are installed there too rather than run with `npx`, which
//! would look in the worktree first and run what a repository put there. An
//! agent is kept once it has answered `initialize`, and is recorded in the
//! daemon's settings; the driver is [`crate::driver::acp::AcpDriver`].

use crate::driver::CommandSpec;
use crate::settings::AcpAgentSettings;
use anyhow::{Context as _, Result, bail, ensure};
use ginka_protocol::model::{RegistryAgent, RegistrySource};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead as _, Read, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Where the registry is published.
const REGISTRY_URL: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Names another address for it: a company's mirror, or a test's.
pub const URL_VARIABLE: &str = "GINKA_ACP_REGISTRY";

/// More than any registry or agent should be; past it a download is stopped.
const REGISTRY_LIMIT: u64 = 16 * 1024 * 1024;
const ARCHIVE_LIMIT: u64 = 2 * 1024 * 1024 * 1024;

/// How long an agent just installed is given to answer. The first start of
/// one can unpack itself.
const HELLO_TIMEOUT: Duration = Duration::from_secs(60);

/// The registry's entries that are an agent Ginka drives itself, or an
/// adapter over one, and which that is. Installing those would offer the same
/// agent twice, the second time without what Ginka knows about it.
const COVERED: &[(&str, &str)] = &[
    ("claude-acp", "claude"),
    ("codex-acp", "codex"),
    ("gemini", "gemini"),
    ("github-copilot-cli", "copilot"),
    ("grok-build", "grok"),
    ("kimi", "kimi"),
    ("kimi-code", "kimi"),
    ("opencode", "opencode"),
    ("opencode-v2", "opencode"),
    ("qwen-code", "qwen"),
];

/// The registry as published, as far as Ginka reads it.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    agents: Vec<Entry>,
}

#[derive(Debug, Clone, Deserialize)]
struct Entry {
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    distribution: Distribution,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Distribution {
    #[serde(default)]
    binary: BTreeMap<String, Archive>,
    npx: Option<Package>,
    uvx: Option<Package>,
}

#[derive(Debug, Clone, Deserialize)]
struct Archive {
    archive: String,
    sha256: Option<String>,
    cmd: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Package {
    package: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

/// The way an agent is installed on this machine.
enum Plan<'a> {
    Archive(&'a Archive),
    Npm(&'a Package),
    PyPi(&'a Package),
}

/// An id, or a version, that is safe as the name of a directory.
fn is_plain(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

/// This machine, as the registry's binaries are keyed.
fn platform() -> String {
    let system = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let libc = if cfg!(target_env = "musl") {
        "-musl"
    } else {
        ""
    };
    format!("{system}-{}{libc}", std::env::consts::ARCH)
}

impl Registry {
    /// Read the published document. An entry that cannot be read, such as one
    /// of a shape that is newer than this build, is left out, not the rest.
    pub fn parse(json: &str) -> Result<Self> {
        let document: Value = serde_json::from_str(json).context("the registry is not JSON")?;
        let listed = document["agents"]
            .as_array()
            .context("the registry lists no agents")?;
        let agents = listed
            .iter()
            .filter_map(
                |entry| match serde_json::from_value::<Entry>(entry.clone()) {
                    Ok(entry) if is_plain(&entry.id) && is_plain(&entry.version) => Some(entry),
                    Ok(entry) => {
                        tracing::warn!(id = entry.id, "a registry entry is named oddly");
                        None
                    }
                    Err(error) => {
                        tracing::warn!(%error, "could not read a registry entry");
                        None
                    }
                },
            )
            .collect();
        Ok(Self { agents })
    }

    /// Fetch and read it. Blocks on the network.
    pub fn fetch() -> Result<Self> {
        let url = std::env::var(URL_VARIABLE).unwrap_or_else(|_| REGISTRY_URL.to_string());
        let mut text = String::new();
        open(&url)
            .and_then(|body| Ok(body.take(REGISTRY_LIMIT).read_to_string(&mut text)?))
            .with_context(|| format!("could not read the ACP registry at {url}"))?;
        Self::parse(&text)
    }

    fn get(&self, id: &str) -> Option<&Entry> {
        self.agents.iter().find(|entry| entry.id == id)
    }

    /// The release of `id` that is out.
    pub fn latest(&self, id: &str) -> Option<&str> {
        self.get(id).map(|entry| entry.version.as_str())
    }

    /// What to show: everything in the registry, and whatever is installed
    /// that it no longer has. By name.
    pub fn listing(&self, installed: &BTreeMap<String, AcpAgentSettings>) -> Vec<RegistryAgent> {
        let mut agents: Vec<RegistryAgent> = self
            .agents
            .iter()
            .map(|entry| entry.listed(installed.get(&entry.id)))
            .collect();
        agents.extend(
            installed
                .iter()
                .filter(|(id, _)| self.get(id).is_none())
                .map(|(id, agent)| RegistryAgent {
                    id: id.clone(),
                    name: agent.name.clone(),
                    version: agent.version.clone(),
                    description: String::new(),
                    license: None,
                    website: None,
                    source: None,
                    checksum: false,
                    installed: Some(agent.version.clone()),
                    covered_by: None,
                }),
        );
        agents.sort_by_key(|agent| agent.name.to_lowercase());
        agents
    }
}

impl Entry {
    /// A binary for this machine first: it needs nothing else here to run.
    fn plan(&self) -> Option<Plan<'_>> {
        let distribution = &self.distribution;
        distribution
            .binary
            .get(&platform())
            .map(Plan::Archive)
            .or(distribution.npx.as_ref().map(Plan::Npm))
            .or(distribution.uvx.as_ref().map(Plan::PyPi))
    }

    fn listed(&self, installed: Option<&AcpAgentSettings>) -> RegistryAgent {
        let plan = self.plan();
        RegistryAgent {
            id: self.id.clone(),
            name: self.name.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            license: self.license.clone(),
            website: self.website.clone().or_else(|| self.repository.clone()),
            source: plan.as_ref().map(|plan| match plan {
                Plan::Archive(_) => RegistrySource::Download,
                Plan::Npm(_) => RegistrySource::Npm,
                Plan::PyPi(_) => RegistrySource::PyPi,
            }),
            // npm and PyPI check what they download themselves.
            checksum: !matches!(plan, Some(Plan::Archive(Archive { sha256: None, .. }))),
            installed: installed.map(|agent| agent.version.clone()),
            covered_by: covered_by(&self.id).map(str::to_string),
        }
    }
}

/// The agent of Ginka's own list that a registry entry is, if it is one.
pub fn covered_by(id: &str) -> Option<&'static str> {
    COVERED
        .iter()
        .find(|(entry, _)| *entry == id)
        .map(|(_, driver)| *driver)
}

/// Install the registry's release of `id` under `root`, and check that it
/// answers. Blocks for as long as the download takes. A failure leaves
/// nothing behind, and an earlier release where it was.
pub fn install(registry: &Registry, id: &str, root: &Path) -> Result<AcpAgentSettings> {
    let entry = registry
        .get(id)
        .with_context(|| format!("the ACP registry has no agent called {id}"))?;
    if let Some(driver) = covered_by(id) {
        bail!("Ginka already runs {} itself, as `{driver}`", entry.name);
    }
    let plan = entry.plan().with_context(|| {
        format!(
            "{} has no release for this machine ({})",
            entry.name,
            platform()
        )
    })?;

    // Never over an earlier one, which a turn may be running from.
    let home = root.join(id);
    let directory = std::iter::once(home.join(&entry.version))
        .chain((2..).map(|n| home.join(format!("{}~{n}", entry.version))))
        .find(|path| !path.exists())
        .context("no directory is free")?;
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("creating {}", directory.display()))?;
    let installed = put(entry, &plan, &directory);
    if installed.is_err() {
        let _ = std::fs::remove_dir_all(&directory);
        // Only when there is no other release in it.
        let _ = std::fs::remove_dir(&home);
    }
    installed.with_context(|| format!("could not install {}", entry.name))
}

fn put(entry: &Entry, plan: &Plan<'_>, directory: &Path) -> Result<AcpAgentSettings> {
    let (program, args, env) = match plan {
        Plan::Archive(archive) => (unpack(archive, directory)?, &archive.args, &archive.env),
        Plan::Npm(package) => (
            npm(&package.package, directory)?,
            &package.args,
            &package.env,
        ),
        Plan::PyPi(package) => (
            uv(&package.package, directory)?,
            &package.args,
            &package.env,
        ),
    };
    let mut agent = AcpAgentSettings {
        name: entry.name.clone(),
        version: entry.version.clone(),
        program: program.to_string_lossy().into_owned(),
        args: args.clone(),
        env: env.clone(),
        remembers: true,
    };
    let hello = Connection::open(&agent.command(), directory)?.initialize(HELLO_TIMEOUT)?;
    agent.remembers = remembers(&hello);
    Ok(agent)
}

/// Whether an agent that said `hello` can pick a conversation up again in
/// another process.
fn remembers(hello: &Value) -> bool {
    let capabilities = &hello["agentCapabilities"];
    capabilities["loadSession"] == json!(true)
        || capabilities["sessionCapabilities"]["resume"].is_object()
}

/// Open `url` for reading. Only over TLS, or from this machine.
pub(crate) fn open(url: &str) -> Result<Box<dyn Read>> {
    let parsed = url::Url::parse(url).with_context(|| format!("{url} is not an address"))?;
    let here = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        parsed.scheme() == "https" || (parsed.scheme() == "http" && here),
        "{url} is not an https address"
    );
    let config = ureq::Agent::config_builder();
    let config = if here { config.proxy(None) } else { config };
    let agent: ureq::Agent = config
        .https_only(!here)
        // The machine's own certificates, as npm, uv and git go by: a
        // company's proxy is trusted there and nowhere else.
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .build()
        .into();
    Ok(Box::new(agent.get(url).call()?.into_body().into_reader()))
}

/// Download an archive, check it, and put what is in it into `directory`.
/// Answers with the program to run.
fn unpack(archive: &Archive, directory: &Path) -> Result<PathBuf> {
    let program = inside(directory, &archive.cmd)?;
    let file = directory.join(".download");
    let digest = download(&archive.archive, &file)?;
    if let Some(expected) = &archive.sha256 {
        ensure!(
            digest.eq_ignore_ascii_case(expected),
            "the download is not what the registry says it is: its SHA-256 is {digest}, \
             and {expected} was published"
        );
    }
    let mut magic = [0; 4];
    let read = std::fs::File::open(&file)?.read(&mut magic)?;
    // By what it is: some are served from addresses with no name in them.
    match &magic[..read] {
        [0x1f, 0x8b, ..] => untar(flate2::read::GzDecoder::new(reader(&file)?), directory)?,
        [b'B', b'Z', b'h', ..] => untar(bzip2::read::BzDecoder::new(reader(&file)?), directory)?,
        [b'P', b'K', ..] => unzip(&file, directory)?,
        _ => {
            if let Some(parent) = program.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&file, &program)?;
        }
    }
    std::fs::remove_file(&file)?;
    ensure!(
        program.is_file(),
        "the download has no {} in it",
        archive.cmd
    );
    make_executable(&program)?;
    Ok(program)
}

#[cfg_attr(not(unix), allow(unused_variables))]
fn make_executable(program: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(program)?.permissions().mode();
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(mode | 0o755))?;
    }
    Ok(())
}

/// `cmd` in `directory`, and nowhere else.
fn inside(directory: &Path, cmd: &str) -> Result<PathBuf> {
    let relative = Path::new(cmd);
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::CurDir | Component::Normal(_)))
            && relative.file_name().is_some(),
        "{cmd} is not a path inside the download"
    );
    Ok(directory.join(
        relative
            .components()
            .filter(|part| *part != Component::CurDir)
            .collect::<PathBuf>(),
    ))
}

fn reader(file: &Path) -> Result<std::io::BufReader<std::fs::File>> {
    Ok(std::io::BufReader::new(std::fs::File::open(file)?))
}

/// Keep `url` in `file`, and answer with its SHA-256.
fn download(url: &str, file: &Path) -> Result<String> {
    let mut body = open(url)
        .with_context(|| format!("downloading {url}"))?
        .take(ARCHIVE_LIMIT + 1);
    let mut kept = std::fs::File::create(file)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        let read = body
            .read(&mut buffer)
            .with_context(|| format!("downloading {url}"))?;
        if read == 0 {
            break;
        }
        total += read as u64;
        ensure!(total <= ARCHIVE_LIMIT, "{url} is too large to be an agent");
        hash.update(&buffer[..read]);
        kept.write_all(&buffer[..read])?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// The crate leaves out whatever would land outside `directory`.
fn untar(stream: impl Read, directory: &Path) -> Result<()> {
    tar::Archive::new(stream)
        .unpack(directory)
        .context("unpacking the download")
}

/// With the system's `unzip`, which leaves out what would land outside too.
fn unzip(file: &Path, directory: &Path) -> Result<()> {
    run(std::process::Command::new("unzip")
        .args(["-q", "-o"])
        .arg(file)
        .arg("-d")
        .arg(directory))
    .context("unpacking the download")
}

/// Install an npm package, and answer with the program `npx` would run.
fn npm(package: &str, directory: &Path) -> Result<PathBuf> {
    let name = package_name(package)?;
    run(std::process::Command::new("npm")
        .args(["install", "--no-audit", "--no-fund", "--loglevel=error"])
        .arg("--prefix")
        .arg(directory)
        .arg("--")
        .arg(package)
        // A package's folder is where npm looks for its settings.
        .current_dir(directory))?;
    let home = directory.join("node_modules").join(name);
    let manifest = std::fs::read_to_string(home.join("package.json"))
        .context("npm installed no such package")?;
    let program = npm_program(name, &serde_json::from_str(&manifest)?)
        .with_context(|| format!("{name} does not say which program to run"))?;
    // The program itself, not npm's link to it, which npm leaves out for
    // some packages.
    let program = inside(&home, &program)?;
    ensure!(program.is_file(), "{name} has no {}", program.display());
    make_executable(&program)?;
    Ok(program)
}

/// `@scope/name@1.2.3` without the version.
fn package_name(package: &str) -> Result<&str> {
    let at = package
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '@')
        .map_or(package.len(), |(at, _)| at);
    let name = &package[..at];
    let plain = |part: &str| is_plain(part.trim_start_matches('_'));
    let valid = match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, name)| plain(scope) && plain(name)),
        None => plain(name),
    };
    ensure!(valid, "{package} is not the name of a package");
    Ok(name)
}

/// Which of a package's programs `npx` runs, by its path in the package: its
/// only one, or the one called what the package is.
fn npm_program(package: &str, manifest: &Value) -> Option<String> {
    let own = package.rsplit('/').next()?;
    let program = match &manifest["bin"] {
        Value::Object(programs) if programs.len() == 1 => programs.values().next()?,
        Value::Object(programs) => programs.get(own)?,
        only => only,
    };
    program.as_str().map(str::to_string)
}

/// Install a PyPI package with uv, and answer with the program `uvx` would
/// run: the one called what the package is.
fn uv(package: &str, directory: &Path) -> Result<PathBuf> {
    let name = package.split(['@', '=', '[', '<', '>', '~', '!']).next();
    let name = name.filter(|name| is_plain(name));
    let name = name.with_context(|| format!("{package} is not the name of a package"))?;
    let programs = directory.join("bin");
    run(std::process::Command::new("uv")
        .args(["tool", "install", "--quiet", "--"])
        .arg(package)
        .env("UV_TOOL_DIR", directory.join("tools"))
        .env("UV_TOOL_BIN_DIR", &programs)
        .current_dir(directory))?;
    let program = programs.join(name);
    ensure!(
        program.is_file(),
        "{name} installed no program of that name"
    );
    Ok(program)
}

/// Run an installer to its end, and say what it said if it fails.
fn run(command: &mut std::process::Command) -> Result<()> {
    crate::agent::sanitize(command);
    let program = command.get_program().to_string_lossy().into_owned();
    let output = match command.stdin(Stdio::null()).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("this needs `{program}`, which is not installed on this machine")
        }
        Err(error) => return Err(error).with_context(|| format!("running {program}")),
    };
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        last_words(&String::from_utf8_lossy(&output.stderr))
    );
    Ok(())
}

/// The end of what a program said, where the reason is.
fn last_words(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

/// Delete the releases of `id` under `root`, except the one `kept` runs from.
/// Not while a turn may be running one of them.
pub fn prune(root: &Path, id: &str, kept: Option<&AcpAgentSettings>) {
    // From a settings file anyone may have edited.
    if !is_plain(id) {
        return;
    }
    let home = root.join(id);
    let Ok(releases) = std::fs::read_dir(&home) else {
        return;
    };
    for release in releases.flatten().map(|entry| entry.path()) {
        let used = kept.is_some_and(|agent| Path::new(&agent.program).starts_with(&release));
        if !used && let Err(error) = std::fs::remove_dir_all(&release) {
            tracing::warn!(%error, path = %release.display(), "could not delete an agent");
        }
    }
    // Only when nothing is left in it.
    let _ = std::fs::remove_dir(&home);
}

/// Start a program that may just have been written. A child that another thread
/// starts meanwhile holds the file open for writing until it runs its own
/// program, and Linux refuses to run a file that is, so that is waited out.
fn spawn_written(process: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match process.spawn() {
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

/// A conversation with an agent outside of any turn: to see that it answers,
/// and to sign in.
pub struct Connection {
    child: std::process::Child,
    lines: std::sync::mpsc::Receiver<String>,
    complaints: std::sync::mpsc::Receiver<String>,
    next_id: u64,
}

impl Connection {
    /// Start `command` in `cwd`.
    pub fn open(command: &CommandSpec, cwd: &Path) -> Result<Self> {
        let mut process = std::process::Command::new(&command.program);
        process.args(&command.args).current_dir(cwd);
        crate::agent::sanitize(&mut process);
        process.envs(command.env.iter().map(|(key, value)| (key, value)));
        process
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child =
            spawn_written(&mut process).with_context(|| format!("starting {}", command.program))?;
        let stdout = child.stdout.take().context("the agent has no output")?;
        let mut stderr = child.stderr.take().context("the agent has no errors")?;
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let (sender, complaints) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let _ = stderr.read_to_end(&mut said);
            let _ = sender.send(String::from_utf8_lossy(&said).into_owned());
        });
        Ok(Self {
            child,
            lines,
            complaints,
            next_id: 0,
        })
    }

    /// Introduce Ginka, and answer with what the agent says of itself.
    pub fn initialize(&mut self, timeout: Duration) -> Result<Value> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": crate::driver::acp::PROTOCOL_VERSION,
                "clientCapabilities": {
                    "fs": {"readTextFile": false, "writeTextFile": false},
                    "terminal": false,
                    "auth": {"terminal": true},
                    // What it was called before it was part of ACP.
                    "_meta": {"terminal-auth": true},
                },
                "clientInfo": {"name": "ginka", "version": env!("CARGO_PKG_VERSION")},
            }),
            timeout,
        )
    }

    /// Ask for something and wait for the answer.
    pub fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = match self.lines.recv_timeout(left) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    bail!(
                        "the agent did not answer within {} seconds",
                        timeout.as_secs()
                    )
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    let said = self
                        .complaints
                        .recv_timeout(Duration::from_secs(1))
                        .unwrap_or_default();
                    bail!("the agent stopped without answering\n{}", last_words(&said));
                }
            };
            // Some print a greeting before they get to the protocol.
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(asked) = message.get("id") {
                    self.write(&json!({"jsonrpc": "2.0", "id": asked,
                        "error": {"code": crate::driver::acp::METHOD_NOT_FOUND,
                                  "message": "not supported by this client"}}));
                }
                continue;
            }
            if message["id"] != json!(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let reason = error["message"].as_str().unwrap_or("it gave no reason");
                bail!("the agent refused {method}: {reason}");
            }
            return Ok(message["result"].clone());
        }
    }

    /// One that has left is noticed when its answer does not come.
    fn write(&mut self, message: &Value) {
        if let Some(stdin) = self.child.stdin.as_mut() {
            let _ = writeln!(stdin, "{message}").and_then(|()| stdin.flush());
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // Closing its input asks it to leave; one that stays is stopped.
        drop(self.child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One of the ways an agent can be signed in to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    /// The agent's id for it.
    pub id: String,
    /// What the agent calls it.
    pub name: String,
    /// What the agent says about it.
    pub description: Option<String>,
    /// How it is gone through.
    pub how: SignInStep,
}

/// What a way of signing in takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInStep {
    /// The agent does it, usually in the browser.
    Agent,
    /// A command to run at a terminal.
    Terminal(CommandSpec),
    /// Variables the user sets for the agent.
    Variables(Vec<String>),
}

/// The ways to sign in that an agent started with `command` named when it was
/// greeted.
pub fn sign_ins(hello: &Value, command: &CommandSpec) -> Vec<SignIn> {
    let words = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|word| word.as_str().map(str::to_string))
            .collect()
    };
    let with_env = |mut command: CommandSpec, value: &Value| {
        for (key, value) in value.as_object().into_iter().flatten() {
            if let Some(value) = value.as_str() {
                command = command.env(key, value);
            }
        }
        command
    };
    let methods = hello["authMethods"].as_array();
    methods
        .into_iter()
        .flatten()
        .filter_map(|method| {
            let id = method["id"].as_str()?.to_string();
            let old = &method["_meta"]["terminal-auth"];
            let how = match (method["type"].as_str(), old["command"].as_str()) {
                (Some("terminal"), _) => SignInStep::Terminal(with_env(
                    command.clone().args(words(&method["args"])),
                    &method["env"],
                )),
                (Some("env_var"), _) => SignInStep::Variables(
                    method["vars"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|variable| variable["name"].as_str())
                        .chain(method["varName"].as_str())
                        .map(str::to_string)
                        .collect(),
                ),
                (_, Some(program)) => SignInStep::Terminal(with_env(
                    CommandSpec::new(program).args(words(&old["args"])),
                    &old["env"],
                )),
                _ => SignInStep::Agent,
            };
            Some(SignIn {
                name: method["name"].as_str().unwrap_or(&id).to_string(),
                description: method["description"].as_str().map(str::to_string),
                id,
                how,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry(agents: Value) -> Registry {
        Registry::parse(&json!({"version": "1.0.0", "agents": agents}).to_string()).unwrap()
    }

    #[test]
    fn the_listing_says_how_each_agent_would_be_installed_here() {
        let registry = registry(json!([
            {"id": "zed-one", "name": "Zed One", "version": "1.0.0", "description": "d",
             "distribution": {"binary": {platform(): {"archive": "https://x/a.tgz", "cmd": "./a"}},
                              "npx": {"package": "a@1.0.0"}}},
            {"id": "alpha", "name": "alpha", "version": "2.0.0", "description": "d",
             "distribution": {"npx": {"package": "alpha@2.0.0"}}},
            {"id": "elsewhere", "name": "Elsewhere", "version": "1.0.0", "description": "d",
             "distribution": {"binary": {"plan9-mips": {"archive": "https://x/a", "cmd": "a"}}}},
            {"id": "gemini", "name": "Gemini CLI", "version": "1.0.0", "description": "d",
             "distribution": {"npx": {"package": "@google/gemini-cli"}}},
            {"id": "../evil", "name": "Evil", "version": "1.0.0", "distribution": {}},
            {"id": "newer", "distribution": "of a shape yet to come"},
        ]));
        let installed = BTreeMap::from([(
            "gone".to_string(),
            AcpAgentSettings {
                name: "Gone".into(),
                version: "0.1.0".into(),
                ..Default::default()
            },
        )]);
        let listed = registry.listing(&installed);
        let said: Vec<_> = listed
            .iter()
            .map(|agent| (agent.id.as_str(), agent.source, agent.checksum))
            .collect();
        assert_eq!(
            said,
            [
                ("alpha", Some(RegistrySource::Npm), true),
                ("elsewhere", None, true),
                ("gemini", Some(RegistrySource::Npm), true),
                ("gone", None, false),
                ("zed-one", Some(RegistrySource::Download), false),
            ]
        );
        assert_eq!(listed[2].covered_by.as_deref(), Some("gemini"));
        assert_eq!(listed[3].installed.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn what_ginka_runs_itself_is_not_installed_a_second_time() {
        let registry = registry(
            json!([{"id": "codex-acp", "name": "Codex", "version": "1.0.0",
            "distribution": {"npx": {"package": "codex-acp"}}}]),
        );
        let root = tempfile::tempdir().unwrap();
        let error = install(&registry, "codex-acp", root.path()).unwrap_err();
        assert!(error.to_string().contains("`codex`"), "{error}");
        assert!(install(&registry, "nobody", root.path()).is_err());
        // Each is an agent this build has.
        let drivers = crate::driver::Registry::with_defaults();
        assert!(COVERED.iter().all(|(_, id)| drivers.get(id).is_some()));
    }

    #[test]
    fn a_program_is_looked_for_only_inside_the_download() {
        let root = Path::new("/x");
        assert_eq!(inside(root, "./bin/a").unwrap(), Path::new("/x/bin/a"));
        for outside in ["../a", "/bin/sh", "a/../../b", ".", ""] {
            assert!(inside(root, outside).is_err(), "{outside}");
        }
    }

    #[test]
    fn nothing_is_fetched_over_a_connection_anyone_can_change() {
        assert!(open("http://example.com/agent.tgz").is_err());
        assert!(open("file:///etc/passwd").is_err());
    }

    #[test]
    fn the_program_of_a_package_is_the_one_npx_runs() {
        assert_eq!(package_name("@a/b@1.2.3").unwrap(), "@a/b");
        assert_eq!(package_name("cline@3.0.77").unwrap(), "cline");
        assert_eq!(package_name("cline").unwrap(), "cline");
        for odd in ["@a/../../b", "--global", "git+ssh://x", "../x", "@a"] {
            assert!(package_name(odd).is_err(), "{odd}");
        }
        let program = |bin: Value| npm_program("@a/tool", &json!({"bin": bin}));
        assert_eq!(program(json!("x.js")).as_deref(), Some("x.js"));
        assert_eq!(program(json!({"other": "x.js"})).as_deref(), Some("x.js"));
        assert_eq!(
            program(json!({"other": "x.js", "tool": "y.js"})).as_deref(),
            Some("y.js")
        );
        assert_eq!(program(json!({"a": "x.js", "b": "y.js"})), None);
    }

    /// Serve `files` by path from this machine, and say at which address.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
                let asked = lines.next().unwrap().unwrap();
                while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                let path = asked.split(' ').nth(1).unwrap();
                let (_, body) = files.iter().find(|(name, _)| *name == path).unwrap();
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        address
    }

    #[cfg(unix)]
    #[test]
    fn a_download_is_checked_unpacked_and_kept_once_it_answers() {
        // Says something first, and wants its argument and its variable.
        let agent = b"#!/bin/sh\n[ \"$1\" = acp ] && [ \"$MODE\" = on ] || exit 3\necho hello\nread -r line\n\
            echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"agentCapabilities\":{\"sessionCapabilities\":{\"resume\":{}}}}}'\n";
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(agent.len() as u64);
        header.set_mode(0o644);
        tar.append_data(&mut header, "bin/agent", &agent[..])
            .unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let sha256 = format!("{:x}", Sha256::digest(&archive));
        let address = serve(vec![("/a.tgz?os=x", archive)]);
        let published = |sha256: &str, args: Value| {
            registry(
                json!([{"id": "a", "name": "A", "version": "1.0", "distribution": {"binary": {
                platform(): {"archive": format!("{address}/a.tgz?os=x"), "cmd": "./bin/agent",
                             "sha256": sha256, "args": args, "env": {"MODE": "on"}}}}}]),
            )
        };
        let root = tempfile::tempdir().unwrap();
        let left = || {
            std::fs::read_dir(root.path().join("a"))
                .map_or(0, |releases| releases.flatten().count())
        };

        let other = published(&"0".repeat(64), json!(["acp"]));
        let error = install(&other, "a", root.path()).unwrap_err();
        assert!(format!("{error:#}").contains("SHA-256"), "{error:#}");
        let silent = published(&sha256, json!([]));
        let error = install(&silent, "a", root.path()).unwrap_err();
        assert!(format!("{error:#}").contains("stopped"), "{error:#}");
        assert_eq!(left(), 0, "nothing of a failed one stays");

        let good = published(&sha256, json!(["acp"]));
        let first = install(&good, "a", root.path()).unwrap();
        assert!(first.remembers);
        assert!(Path::new(&first.program).ends_with("a/1.0/bin/agent"));
        // Again, while the first may be running.
        let second = install(&good, "a", root.path()).unwrap();
        assert_ne!(first.program, second.program);
        assert_eq!(left(), 2);
    }

    /// Writing to a program is how another thread's child looks for a moment.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_still_open_for_writing_is_waited_for() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let agent = home.path().join("agent");
        std::fs::write(&agent, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&agent)
            .unwrap();
        let closing = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(writer);
        });
        let command = CommandSpec::new(agent.to_string_lossy());
        Connection::open(&command, home.path()).unwrap();
        closing.join().unwrap();
    }

    #[test]
    fn only_the_release_in_use_is_kept() {
        let root = tempfile::tempdir().unwrap();
        for release in ["a/1.0", "a/2.0", "b/1.0"] {
            std::fs::create_dir_all(root.path().join(release)).unwrap();
        }
        let kept = AcpAgentSettings {
            program: root.path().join("a/2.0/bin/a").to_string_lossy().into(),
            ..Default::default()
        };
        prune(root.path(), "a", Some(&kept));
        prune(root.path(), "..", None);
        let there = |release: &str| root.path().join(release).exists();
        assert!(!there("a/1.0") && there("a/2.0") && there("b/1.0"));
        prune(root.path(), "a", None);
        assert!(!there("a") && there("b/1.0"));
    }

    #[test]
    fn each_way_to_sign_in_is_read_for_what_it_takes() {
        let command = CommandSpec::new("/acp/agent").arg("acp");
        let hello = json!({"authMethods": [
            {"id": "web", "name": "Browser"},
            {"id": "tui", "name": "Terminal", "type": "terminal", "args": ["--setup"],
             "env": {"A": "1"}},
            {"id": "old", "name": "Old", "_meta": {"terminal-auth":
                {"command": "agent", "args": ["login"]}}},
            {"id": "key", "name": "Key", "type": "env_var", "vars": [{"name": "AGENT_KEY"}]},
        ]});
        let how: Vec<_> = sign_ins(&hello, &command)
            .into_iter()
            .map(|way| way.how)
            .collect();
        assert_eq!(
            how,
            [
                SignInStep::Agent,
                SignInStep::Terminal(command.clone().arg("--setup").env("A", "1")),
                SignInStep::Terminal(CommandSpec::new("agent").arg("login")),
                SignInStep::Variables(vec!["AGENT_KEY".into()]),
            ]
        );
        assert!(sign_ins(&json!({}), &command).is_empty());
    }
}
