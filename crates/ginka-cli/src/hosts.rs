//! `ginka host …` and `--host`: the other machines there is a daemon on.
//!
//! The registry is this machine's own file (`ginka-core::hosts`), so these
//! commands are the ones that are not a daemon request. See `docs/hosts.md`.

use anyhow::{Context, Result};
use clap::Subcommand;
use ginka_client::{Client, Discovery, SshHost};
use ginka_core::Paths;
use ginka_core::hosts::{Host, Hosts};
use ginka_protocol::model::MachineInfo;
use std::path::Path;
use std::time::Duration;

/// `ginka host …`.
#[derive(Subcommand)]
pub enum HostCommand {
    /// Register a machine, and say whether its daemon answers.
    ///
    /// It needs `ginka` installed and an ssh login that asks for nothing: a
    /// key in your agent, and its host key already accepted.
    Add {
        /// What to call it: letters, digits, `-`, `_` and `.`.
        name: String,
        /// The ssh destination: `user@machine`, or a `Host` from your ssh
        /// config. The name itself when omitted.
        ssh: Option<String>,
        /// The `ginka` command there, when it is not on the PATH of a
        /// non-interactive shell.
        #[arg(long, default_value = "ginka")]
        ginka: String,
        /// Do not offer it to agents; only you use it.
        #[arg(long)]
        no_agents: bool,
    },
    /// List the registered machines.
    List,
    /// Connect to one machine, or all of them, and report what each has.
    Check {
        /// The machine's name, as shown by `host list`.
        name: Option<String>,
    },
    /// Forget a machine. Nothing on it is touched.
    Remove {
        /// The machine's name, as shown by `host list`.
        name: String,
    },
}

/// What asking a machine came to.
#[derive(serde::Serialize)]
pub struct Checked {
    /// The name it is registered under.
    pub name: String,
    /// What it has, when it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineInfo>,
    /// Why it did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How `ginka-client` is told about a registered machine.
pub fn ssh(name: &str, host: &Host) -> SshHost {
    SshHost {
        name: name.to_string(),
        target: host.ssh.clone(),
        ginka: host.ginka.clone(),
    }
}

/// The machine registered as `name`.
pub fn find(paths: &Paths, name: &str) -> Result<SshHost> {
    Ok(ssh(name, Hosts::load(paths)?.get(name)?))
}

/// A connection to another machine's daemon.
pub async fn connect(paths: &Paths, host: SshHost) -> Result<Client> {
    Discovery::new(paths.daemon_handshake())
        .on_host(Some(host))
        .connect(None)
        .await
}

/// Ask every one of `hosts` at once, for at most `limit` each: one machine
/// that is asleep should not hold up the others.
pub async fn check(paths: &Paths, hosts: Vec<SshHost>, limit: Duration) -> Vec<Checked> {
    let asked: Vec<_> = hosts
        .into_iter()
        .map(|host| {
            let paths = paths.clone();
            smol::spawn(async move {
                let name = host.name.clone();
                let answer = smol::future::or(
                    async { connect(&paths, host).await?.machine().await },
                    async {
                        smol::Timer::after(limit).await;
                        Err(anyhow::anyhow!("no answer within {} s", limit.as_secs()))
                    },
                )
                .await;
                match answer {
                    Ok(machine) => Checked {
                        name,
                        machine: Some(machine),
                        error: None,
                    },
                    Err(error) => Checked {
                        name,
                        machine: None,
                        error: Some(format!("{error:#}")),
                    },
                }
            })
        })
        .collect();
    let mut answers = Vec::new();
    for answer in asked {
        answers.push(answer.await);
    }
    answers
}

/// Carry out `ginka host …`.
pub fn run(paths: &Paths, command: HostCommand, json: bool) -> Result<()> {
    let mut hosts = Hosts::load(paths)?;
    match command {
        HostCommand::Add {
            name,
            ssh: target,
            ginka,
            no_agents,
        } => {
            let host = Host {
                ssh: target.unwrap_or_else(|| name.clone()),
                ginka,
                agents: !no_agents,
            };
            let asked = ssh(&name, &host);
            hosts.add(&name, host)?;
            hosts.save(paths)?;
            // Registered either way: a machine that is off now is still one.
            report(&smol::block_on(check(paths, vec![asked], LIMIT)), json)
        }
        HostCommand::List => {
            if json {
                println!("{}", serde_json::to_string_pretty(&hosts)?);
            } else if hosts.hosts.is_empty() {
                println!("{}", rust_i18n::t!("cli.host.empty"));
            }
            if !json {
                for (name, host) in &hosts.hosts {
                    let note = if host.agents {
                        String::new()
                    } else {
                        format!("\t{}", rust_i18n::t!("cli.host.no_agents"))
                    };
                    println!("{name}\t{}{note}", host.ssh);
                }
            }
            Ok(())
        }
        HostCommand::Check { name } => {
            let asked = match name {
                Some(name) => vec![ssh(&name, hosts.get(&name)?)],
                None => hosts
                    .hosts
                    .iter()
                    .map(|(name, host)| ssh(name, host))
                    .collect(),
            };
            let answers = smol::block_on(check(paths, asked, LIMIT));
            report(&answers, json)?;
            anyhow::ensure!(
                answers.iter().all(|answer| answer.error.is_none()),
                "{}",
                rust_i18n::t!("cli.host.unreachable")
            );
            Ok(())
        }
        HostCommand::Remove { name } => {
            hosts.get(&name)?;
            hosts.remove(&name);
            hosts.save(paths)?;
            println!("{}", rust_i18n::t!("cli.done"));
            Ok(())
        }
    }
}

/// How long a person waits for a machine: enough for it to start its daemon.
const LIMIT: Duration = Duration::from_secs(45);

fn report(answers: &[Checked], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(answers)?);
        return Ok(());
    }
    for answer in answers {
        match (&answer.machine, &answer.error) {
            (Some(machine), _) => println!("{}\t{}", answer.name, machine.summary()),
            (None, error) => println!("{}\t{}", answer.name, error.as_deref().unwrap_or_default()),
        }
    }
    Ok(())
}

/// Run this same command on `host`, in this terminal.
///
/// For the few commands that are not a request but something done in front of
/// the reader: a vendor's sign-in, an index being built, a CLI resumed.
pub fn run_there(host: &SshHost) -> Result<()> {
    let arguments = without_host(std::env::args().skip(1));
    let status = host.command(&arguments).status().context("running ssh")?;
    anyhow::ensure!(status.success(), "{}: {status}", host.name);
    Ok(())
}

/// The command line less `--host` and its name.
fn without_host(arguments: impl Iterator<Item = String>) -> Vec<String> {
    let mut kept = Vec::new();
    let mut arguments = arguments;
    while let Some(argument) = arguments.next() {
        if argument == "--host" {
            arguments.next();
        } else if !argument.starts_with("--host=") {
            kept.push(argument);
        }
    }
    kept
}

/// A folder on another machine has to be named, and named whole: this
/// directory is not one there, and the daemon's own is nobody's idea of here.
pub fn check_path(path: Option<&Path>) -> Result<()> {
    let text = path.map(|path| path.to_string_lossy()).unwrap_or_default();
    let drive = text.as_bytes().get(1) == Some(&b':');
    anyhow::ensure!(
        text.starts_with('/') || drive,
        "{}",
        rust_i18n::t!("cli.host.path")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_run_there_does_not_name_the_host_again() {
        let line = |words: &[&str]| without_host(words.iter().map(|word| word.to_string()));
        assert_eq!(
            line(&["--host", "pc", "account", "login", "codex"]),
            ["account", "login", "codex"]
        );
        assert_eq!(line(&["doctor", "--host=pc"]), ["doctor"]);
    }

    #[test]
    fn a_project_on_another_machine_is_named_by_its_whole_path() {
        assert!(check_path(None).is_err());
        assert!(check_path(Some(Path::new("."))).is_err());
        assert!(check_path(Some(Path::new("src/comet"))).is_err());
        assert!(check_path(Some(Path::new("/home/me/comet"))).is_ok());
        assert!(check_path(Some(Path::new(r"C:\src\comet"))).is_ok());
    }
}
