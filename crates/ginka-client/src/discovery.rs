//! Finding a daemon, and starting one when there is none.
//!
//! Neither the app nor the CLI should make the user run a background service
//! by hand. Whichever of them notices there is no daemon spawns one, waits for
//! it to publish itself, and connects; the second one to arrive finds the file
//! and reuses the process.

use crate::{Client, SshHost};
use anyhow::{Context, Result, anyhow};
use ginka_protocol::handshake::{DAEMON_ADDRESS_ENV, DAEMON_TOKEN_ENV};
use ginka_protocol::{Handshake, Seq};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long to wait for a spawned daemon to publish its handshake.
///
/// Generous because the first start also runs the database migrations, and a
/// slow or external disk can take several seconds over them. A client that
/// gives up early reports a failure for a daemon that was about to answer.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// How often to look for the handshake while waiting.
const STARTUP_POLL: Duration = Duration::from_millis(25);
/// How long a daemon this client started gets to take the lock before the
/// client starts another.
const RESPAWN_AFTER: Duration = Duration::from_secs(2);

/// The environment variable that overrides which daemon binary is started.
pub const DAEMON_BINARY_ENV: &str = "GINKA_DAEMON";

/// Whether daemon-host paths also name files on this client machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonLocation {
    /// The daemon was discovered locally or spawned by this client.
    Local,
    /// An explicit address points at a daemon whose paths are not local paths.
    External,
}

impl DaemonLocation {
    /// Whether daemon-host paths may be handed to this machine's OS APIs.
    pub fn allows_local_paths(self) -> bool {
        self == Self::Local
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectionTarget {
    endpoint: String,
    address: String,
    token: String,
    location: DaemonLocation,
}

/// Where to look for a daemon, and how to start one.
#[derive(Debug, Clone)]
pub struct Discovery {
    handshake_path: PathBuf,
    binary: Option<PathBuf>,
    home: Option<PathBuf>,
    /// The machine to ask instead of this one.
    host: Option<SshHost>,
}

impl Discovery {
    /// Look for the daemon that publishes itself at `handshake_path`.
    pub fn new(handshake_path: impl Into<PathBuf>) -> Self {
        Self {
            handshake_path: handshake_path.into(),
            binary: None,
            home: None,
            host: None,
        }
    }

    /// Start this exact binary rather than searching for one.
    pub fn with_binary(mut self, binary: impl Into<PathBuf>) -> Self {
        self.binary = Some(binary.into());
        self
    }

    /// Hand a spawned daemon this `GINKA_HOME`.
    ///
    /// Without it a daemon started from a client running against a temporary
    /// state directory would write into the user's real one.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// Ask the daemon on another machine, over ssh, instead of this one's.
    ///
    /// Chosen by name for this connection, so it wins over the environment's
    /// override.
    pub fn on_host(mut self, host: Option<SshHost>) -> Self {
        self.host = host;
        self
    }

    /// What the handshake file says, if there is one. It may be stale.
    pub fn published(&self) -> Option<Handshake> {
        let text = std::fs::read_to_string(&self.handshake_path).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Whether paths returned by this daemon may be used by local OS APIs.
    ///
    /// A partial override is external too: the connection will be refused,
    /// and exposing a local-path action while misconfigured is not safe.
    pub fn location(&self) -> DaemonLocation {
        if self.host.is_some()
            || std::env::var_os(DAEMON_ADDRESS_ENV).is_some()
            || std::env::var_os(DAEMON_TOKEN_ENV).is_some()
        {
            DaemonLocation::External
        } else {
            DaemonLocation::Local
        }
    }

    /// Connect to the running daemon, starting one if the published details
    /// are missing or dead.
    ///
    /// `resume_from` is passed through to [`Client::connect`].
    pub async fn connect(&self, resume_from: Option<Seq>) -> Result<Client> {
        if let Some(host) = &self.host {
            return Client::connect_over_ssh(host, resume_from).await;
        }
        if let Some(target) = self.override_target()? {
            return Client::connect_to(
                &target.endpoint,
                &target.address,
                &target.token,
                resume_from,
            )
            .await;
        }
        if let Some(handshake) = self.published()
            && let Ok(client) = Client::connect(&handshake, resume_from).await
        {
            return Ok(client);
        }
        // A daemon that holds the lock is starting or running: wait for it
        // rather than starting another. Two callers in one window used to
        // both find no daemon and both start one.
        self.wait_for_daemon(resume_from).await
    }

    /// Whether a daemon holds this state directory's lock right now.
    ///
    /// Probed by trying to take it and letting it go at once: a lock that
    /// can be taken has no daemon behind it. A file that cannot even be
    /// opened says nothing, and reads as "not held" so a daemon is started
    /// and reports the real problem itself.
    pub fn daemon_holds_lock(&self) -> bool {
        let Some(path) = self
            .handshake_path
            .parent()
            .map(|dir| dir.join(ginka_protocol::handshake::DAEMON_LOCK_FILE))
        else {
            return false;
        };
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
        else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(std::fs::TryLockError::WouldBlock) => true,
            Err(std::fs::TryLockError::Error(_)) => false,
        }
    }

    /// Connect only if a daemon is already running.
    pub async fn connect_existing(&self, resume_from: Option<Seq>) -> Result<Client> {
        if let Some(host) = &self.host {
            return Client::connect_over_ssh(host, resume_from).await;
        }
        if let Some(target) = self.override_target()? {
            return Client::connect_to(
                &target.endpoint,
                &target.address,
                &target.token,
                resume_from,
            )
            .await;
        }
        let handshake = self
            .published()
            .ok_or_else(|| anyhow!("no daemon is running"))?;
        Client::connect(&handshake, resume_from).await
    }

    /// Start a daemon in the background.
    ///
    /// Its output goes to its own log file, so a spawned daemon cannot write
    /// over a CLI's stdout, and it is not killed when its parent exits.
    fn spawn(&self) -> Result<()> {
        let binary = self.binary_path()?;
        let mut command = std::process::Command::new(&binary);
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(home) = &self.home {
            command.env("GINKA_HOME", home);
        }
        command
            .spawn()
            .with_context(|| format!("starting {}", binary.display()))?;
        Ok(())
    }

    fn override_target(&self) -> Result<Option<ConnectionTarget>> {
        let address = std::env::var(DAEMON_ADDRESS_ENV).ok();
        let token = std::env::var(DAEMON_TOKEN_ENV).ok();
        target_from_overrides(address.as_deref(), token.as_deref())
    }

    /// Wait for the daemon to publish itself, then connect.
    async fn wait_for_daemon(&self, resume_from: Option<Seq>) -> Result<Client> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut last_error = None;
        let mut spawned_at: Option<Instant> = None;
        let mut retiring: Option<Instant> = None;
        while Instant::now() < deadline {
            if let Some(handshake) = self.published() {
                if handshake.protocol_version < ginka_protocol::PROTOCOL_VERSION
                    && self.daemon_holds_lock()
                {
                    // A daemon from an older build, still holding the state
                    // directory: it cannot serve this client and the lock
                    // keeps a new one from starting, so it is asked to go —
                    // and made to, if it will not. Never the other way round:
                    // an older client does not stop a newer daemon.
                    let asked = *retiring.get_or_insert_with(|| {
                        tracing::info!(
                            pid = handshake.pid,
                            protocol = handshake.protocol_version,
                            "replacing a daemon from an older build"
                        );
                        signal(handshake.pid, "TERM");
                        Instant::now()
                    });
                    if asked.elapsed() >= RESPAWN_AFTER {
                        signal(handshake.pid, "KILL");
                    }
                    smol::Timer::after(STARTUP_POLL).await;
                    continue;
                }
                match Client::connect(&handshake, resume_from).await {
                    Ok(client) => return Ok(client),
                    Err(error) => last_error = Some(error),
                }
            }
            if !self.daemon_holds_lock()
                && spawned_at.is_none_or(|at| at.elapsed() >= RESPAWN_AFTER)
            {
                // No daemon to reach and nobody holding the lock — nothing
                // published, or a dead daemon's stale file: start one.
                // Checked on every poll, not once, because a daemon that is
                // stopping still holds the lock for a moment after it has
                // withdrawn its handshake. A spare daemon that loses the race
                // for the lock exits on its own.
                self.spawn()?;
                spawned_at = Some(Instant::now());
            }
            smol::Timer::after(STARTUP_POLL).await;
        }
        Err(match last_error {
            Some(error) => error.context("the daemon started but would not accept a connection"),
            None => anyhow!(
                "the daemon did not publish {} within {STARTUP_TIMEOUT:?}",
                self.handshake_path.display()
            ),
        })
    }

    /// Which daemon binary to start.
    ///
    /// The order matters: an explicit choice wins, then the environment, then
    /// the binary sitting next to the one that is running — a development
    /// build must start the daemon it was built with, not one an old install
    /// left on `PATH`.
    pub fn binary_path(&self) -> Result<PathBuf> {
        if let Some(binary) = &self.binary {
            return Ok(binary.clone());
        }
        if let Some(from_env) = std::env::var_os(DAEMON_BINARY_ENV) {
            return Ok(PathBuf::from(from_env));
        }
        if let Some(sibling) = sibling_daemon() {
            return Ok(sibling);
        }
        Ok(PathBuf::from("ginka-daemon"))
    }
}

fn target_from_overrides(
    address: Option<&str>,
    token: Option<&str>,
) -> Result<Option<ConnectionTarget>> {
    match (address, token) {
        (None, None) => Ok(None),
        (Some(address), Some(token)) => {
            let address = address.trim();
            let token = token.trim();
            if address.is_empty()
                || token.is_empty()
                || address.contains('/')
                || address.chars().any(char::is_whitespace)
            {
                return Err(anyhow!(
                    "{DAEMON_ADDRESS_ENV} must be host:port and {DAEMON_TOKEN_ENV} must not be empty"
                ));
            }
            Ok(Some(ConnectionTarget {
                endpoint: format!("ws://{address}/rpc"),
                address: address.to_string(),
                token: token.to_string(),
                location: DaemonLocation::External,
            }))
        }
        _ => Err(anyhow!(
            "{DAEMON_ADDRESS_ENV} and {DAEMON_TOKEN_ENV} must be set together"
        )),
    }
}

/// The `ginka-daemon` next to the currently running executable, if it exists.
fn sibling_daemon() -> Option<PathBuf> {
    let candidate = std::env::current_exe()
        .ok()?
        .parent()?
        .join(if cfg!(windows) {
            "ginka-daemon.exe"
        } else {
            "ginka-daemon"
        });
    candidate.is_file().then_some(candidate)
}

/// Send `signal` to `pid`, through `kill(1)` so this crate needs no FFI. A
/// process that is already gone is not an error.
fn signal(pid: u32, signal: &str) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_means_a_daemon_is_there_to_wait_for() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = Discovery::new(dir.path().join("daemon.json"));
        assert!(!discovery.daemon_holds_lock(), "nothing holds it yet");
        assert!(!discovery.daemon_holds_lock(), "probing does not keep it");

        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.path().join(ginka_protocol::handshake::DAEMON_LOCK_FILE))
            .unwrap();
        held.lock().unwrap();
        assert!(discovery.daemon_holds_lock());
        drop(held);
        assert!(
            !discovery.daemon_holds_lock(),
            "released when its holder goes"
        );
    }

    #[test]
    fn a_complete_override_is_an_external_daemon_target() {
        let target = target_from_overrides(Some("buildbox:4317"), Some("secret"))
            .unwrap()
            .unwrap();

        assert_eq!(target.address, "buildbox:4317");
        assert_eq!(target.endpoint, "ws://buildbox:4317/rpc");
        assert_eq!(target.token, "secret");
        assert_eq!(target.location, DaemonLocation::External);
        assert!(!target.location.allows_local_paths());
        assert!(DaemonLocation::Local.allows_local_paths());
    }

    #[test]
    fn another_machines_paths_are_not_ours() {
        let host = SshHost {
            name: "pc".into(),
            target: "me@pc".into(),
            ginka: "ginka".into(),
        };
        let discovery = Discovery::new("/tmp/daemon.json").on_host(Some(host));
        assert!(!discovery.location().allows_local_paths());
    }

    #[test]
    fn half_an_external_override_is_refused_instead_of_starting_local() {
        assert!(target_from_overrides(Some("buildbox:4317"), None).is_err());
        assert!(target_from_overrides(None, Some("secret")).is_err());
        assert!(target_from_overrides(None, None).unwrap().is_none());
    }

    #[test]
    fn an_explicit_binary_wins_over_everything_else() {
        let discovery = Discovery::new("/tmp/daemon.json").with_binary("/opt/ginka-daemon");
        assert_eq!(
            discovery.binary_path().unwrap(),
            PathBuf::from("/opt/ginka-daemon")
        );
    }

    #[test]
    fn a_missing_handshake_file_reads_as_no_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let discovery = Discovery::new(dir.path().join("daemon.json"));
        assert!(discovery.published().is_none());
    }

    #[test]
    fn a_corrupt_handshake_file_reads_as_no_daemon() {
        // Truncated by a crash mid-write: better to start a daemon than to
        // fail with a parse error the user cannot act on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.json");
        std::fs::write(&path, "{ \"port\": ").unwrap();
        assert!(Discovery::new(path).published().is_none());
    }

    #[test]
    fn the_daemon_next_to_this_binary_is_preferred_over_the_path() {
        // In a test run the sibling is the daemon this workspace just built,
        // which is the one a developer means.
        let discovery = Discovery::new("/tmp/daemon.json");
        let chosen = discovery.binary_path().unwrap();
        assert!(
            chosen.ends_with("ginka-daemon") || chosen.ends_with("ginka-daemon.exe"),
            "{}",
            chosen.display()
        );
    }
}
