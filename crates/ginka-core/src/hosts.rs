//! The other machines a client can reach a Ginka daemon on.
//!
//! `~/.ginka/hosts.json` is client configuration, like `~/.ssh/config`, and
//! not daemon state: it answers *which daemon to ask*, which cannot itself be
//! asked of a daemon. Each entry is an ssh destination; the connection is
//! `ginka-client::ssh`'s. See `docs/hosts.md`.

use crate::Paths;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The registered machines, by the name the reader gave each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hosts {
    /// Keyed by name, so a listing is in a stable order.
    pub hosts: BTreeMap<String, Host>,
}

/// One machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The ssh destination: `user@machine`, or a `Host` alias.
    pub ssh: String,
    /// The `ginka` command there. A non-interactive shell often has a shorter
    /// `PATH` than the user's own, which is when this needs to be a full path.
    #[serde(default = "default_ginka")]
    pub ginka: String,
    /// Whether agents running here may hand work to it. The reader and the
    /// command line can always use it.
    #[serde(default = "default_agents")]
    pub agents: bool,
}

fn default_ginka() -> String {
    "ginka".to_string()
}

fn default_agents() -> bool {
    true
}

impl Host {
    /// A machine at `ssh`, with everything else as it usually is.
    pub fn new(ssh: impl Into<String>) -> Self {
        Self {
            ssh: ssh.into(),
            ginka: default_ginka(),
            agents: true,
        }
    }
}

impl Hosts {
    /// Read the registry. A missing file is an empty one; a broken file is an
    /// error, because writing over it would lose what the reader had.
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.hosts();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).with_context(|| format!("reading {}", path.display()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Write the registry back.
    pub fn save(&self, paths: &Paths) -> Result<()> {
        crate::settings::save(&paths.hosts(), self)
    }

    /// Register `host` as `name`, replacing an earlier entry of that name.
    pub fn add(&mut self, name: &str, host: Host) -> Result<()> {
        validate_name(name)?;
        // ssh would read a leading dash as an option, and an option can run a
        // command (`-oProxyCommand=…`).
        if host.ssh.is_empty()
            || host.ssh.starts_with('-')
            || host
                .ssh
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            bail!("{:?} is not an ssh destination", host.ssh);
        }
        if host.ginka.trim().is_empty() || host.ginka.chars().any(char::is_control) {
            bail!("the ginka command on {name} cannot be empty");
        }
        self.hosts.insert(name.to_string(), host);
        Ok(())
    }

    /// Forget `name`. Says whether it was there.
    pub fn remove(&mut self, name: &str) -> bool {
        self.hosts.remove(name).is_some()
    }

    /// The machine called `name`, or an error that lists the ones there are.
    pub fn get(&self, name: &str) -> Result<&Host> {
        self.hosts.get(name).with_context(|| {
            if self.hosts.is_empty() {
                format!("no host named {name}; register one with `ginka host add`")
            } else {
                let known: Vec<_> = self.hosts.keys().map(String::as_str).collect();
                format!("no host named {name}; one of: {}", known.join(", "))
            }
        })
    }

    /// [`Self::get`] for an agent, which is refused a machine the reader kept
    /// to themselves.
    pub fn for_agent(&self, name: &str) -> Result<&Host> {
        let host = self.get(name)?;
        if !host.agents {
            bail!("{name} is not open to agents");
        }
        Ok(host)
    }
}

/// A name is a word in commands and a file name under `~/.ginka/hosts/`, so
/// it is held to what is safe as both.
fn validate_name(name: &str) -> Result<()> {
    let plain = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if name.is_empty()
        || name.len() > 64
        || !plain
        || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
    {
        bail!("a host name is letters, digits, `-`, `_` and `.`, not {name:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registry_survives_being_written_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        assert_eq!(Hosts::load(&paths).unwrap(), Hosts::default());

        let mut hosts = Hosts::default();
        hosts.add("gaming-pc", Host::new("me@pc.local")).unwrap();
        hosts.save(&paths).unwrap();
        assert_eq!(Hosts::load(&paths).unwrap(), hosts);
        assert!(hosts.remove("gaming-pc"));
        assert!(!hosts.remove("gaming-pc"));
    }

    #[test]
    fn a_broken_registry_is_an_error_rather_than_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_root(dir.path());
        std::fs::write(paths.hosts(), "{ nope").unwrap();
        assert!(Hosts::load(&paths).is_err());
    }

    #[test]
    fn a_destination_that_ssh_would_read_as_an_option_is_refused() {
        let mut hosts = Hosts::default();
        for ssh in ["", "-oProxyCommand=touch /tmp/x", "me@pc rm"] {
            assert!(hosts.add("pc", Host::new(ssh)).is_err(), "{ssh:?}");
        }
    }

    #[test]
    fn a_name_cannot_leave_its_directory() {
        let mut hosts = Hosts::default();
        for name in ["", "..", "../app", "a/b", "a b", "-x"] {
            assert!(hosts.add(name, Host::new("pc")).is_err(), "{name:?}");
        }
    }

    #[test]
    fn an_agent_is_refused_a_host_kept_from_it() {
        let mut hosts = Hosts::default();
        let private = Host {
            agents: false,
            ..Host::new("me@nas")
        };
        hosts.add("nas", private).unwrap();
        assert!(hosts.get("nas").is_ok());
        assert!(hosts.for_agent("nas").is_err());
        let unknown = hosts.get("pc").unwrap_err().to_string();
        assert!(unknown.contains("nas"), "{unknown}");
    }

    #[test]
    fn an_entry_written_by_hand_needs_only_its_destination() {
        let hosts: Hosts = serde_json::from_str(r#"{"hosts":{"pc":{"ssh":"me@pc"}}}"#).unwrap();
        assert_eq!(hosts.get("pc").unwrap(), &Host::new("me@pc"));
    }
}
