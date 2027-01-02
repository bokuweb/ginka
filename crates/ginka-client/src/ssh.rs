//! Reaching a daemon on another machine over `ssh`.
//!
//! The daemon only ever binds loopback, and nothing here changes that: the
//! client runs `ssh <target> ginka daemon stdio`, and the far `ginka` starts
//! its daemon if there is none, prints that daemon's handshake on one line and
//! then copies bytes between its stdio and the loopback socket. Authentication
//! and encryption are ssh's, the user's own `~/.ssh/config` — jump hosts, keys,
//! ports — applies unchanged, and no port is opened on either machine.

use anyhow::{Context, Result, anyhow};
use futures_lite::io::{AsyncRead, AsyncReadExt as _, AsyncWrite};
use ginka_protocol::Handshake;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

/// The environment variable that overrides which `ssh` is run.
pub const SSH_BINARY_ENV: &str = "GINKA_SSH";

/// What the handshake line starts with.
///
/// A prefix rather than the first line: a remote shell's startup files may
/// print a greeting before the command runs, and that must not be read as a
/// handshake.
pub const STDIO_PREFIX: &str = "ginka-stdio ";

/// How long a far daemon gets to be reached, started and to introduce itself.
const GREETING_TIMEOUT: Duration = Duration::from_secs(45);

/// How much a remote shell may print before the handshake.
const MAX_PREAMBLE_BYTES: usize = 64 * 1024;

/// How much of ssh's stderr is kept to explain a failure with.
const MAX_STDERR_BYTES: usize = 4 * 1024;

/// A machine a daemon is reached on, as `ssh` is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    /// What the reader calls it; only used in messages.
    pub name: String,
    /// The destination handed to `ssh`: `user@machine` or a `Host` alias.
    pub target: String,
    /// The `ginka` to run there.
    pub ginka: String,
}

impl SshHost {
    /// The arguments `ssh` is run with.
    ///
    /// `BatchMode` because there is often no terminal to answer a prompt on —
    /// a window or an MCP bridge would hang on an invisible question. The
    /// keepalive is what notices a machine that went to sleep.
    fn arguments(&self) -> Vec<String> {
        vec![
            "-T".into(),
            "-o".into(),
            "BatchMode=yes".into(),
            "-o".into(),
            "ConnectTimeout=10".into(),
            "-o".into(),
            "ServerAliveInterval=15".into(),
            "-o".into(),
            "ServerAliveCountMax=3".into(),
            // Whatever follows is a destination, never an option.
            "--".into(),
            self.target.clone(),
            format!("{} daemon stdio", self.ginka),
        ]
    }

    /// `ssh` ready to run `ginka` with `arguments` there, in this terminal.
    ///
    /// Unlike a connection this may prompt: there is someone to answer.
    pub fn command(&self, arguments: &[String]) -> std::process::Command {
        let remote = std::iter::once(self.ginka.clone())
            .chain(arguments.iter().map(|argument| quoted(argument)))
            .collect::<Vec<_>>()
            .join(" ");
        let mut command = std::process::Command::new(program());
        command.arg("-t").arg("--").arg(&self.target).arg(remote);
        command
    }

    /// Run `ssh` and read the far daemon's handshake.
    pub(crate) async fn open(&self) -> Result<(Handshake, SshStream)> {
        let program = program();
        let mut child = smol::process::Command::new(&program)
            .args(self.arguments())
            .stdin(smol::process::Stdio::piped())
            .stdout(smol::process::Stdio::piped())
            .stderr(smol::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("running {}", program.to_string_lossy()))?;
        let stdin = child.stdin.take().context("ssh has no stdin")?;
        let stdout = child.stdout.take().context("ssh has no stdout")?;
        let mut stderr = child.stderr.take().context("ssh has no stderr")?;

        // Drained for as long as the connection lives: a full pipe would
        // block ssh, and its last words are the only explanation there is.
        let said: Arc<Mutex<Vec<u8>>> = Arc::default();
        let listening = smol::spawn({
            let said = said.clone();
            async move {
                let mut buffer = [0u8; 1024];
                while let Ok(read @ 1..) = stderr.read(&mut buffer).await {
                    let mut said = said.lock().unwrap_or_else(|held| held.into_inner());
                    said.extend_from_slice(&buffer[..read]);
                    let excess = said.len().saturating_sub(MAX_STDERR_BYTES);
                    said.drain(..excess);
                }
            }
        });

        let mut stream = SshStream {
            stdin,
            stdout,
            _child: child,
            _stderr: None,
        };
        let greeted =
            futures_lite::future::or(async { Some(greeting(&mut stream).await) }, async {
                smol::Timer::after(GREETING_TIMEOUT).await;
                None
            })
            .await;
        match greeted {
            Some(Ok(handshake)) => {
                stream._stderr = Some(listening);
                Ok((handshake, stream))
            }
            failure => {
                // Let ssh's explanation land before it is quoted.
                if failure.is_some() {
                    futures_lite::future::or(listening, async {
                        smol::Timer::after(Duration::from_millis(500)).await;
                    })
                    .await;
                }
                let said = said.lock().unwrap_or_else(|held| held.into_inner());
                let said = String::from_utf8_lossy(&said).trim().to_string();
                let why = match failure {
                    Some(Err(error)) => error.to_string(),
                    _ => format!("no answer within {GREETING_TIMEOUT:?}"),
                };
                Err(if said.is_empty() {
                    anyhow!("{}: {why}", self.name)
                } else {
                    anyhow!("{}: {why}: {said}", self.name)
                })
            }
        }
    }
}

/// Refuse a daemon that speaks another protocol, saying which side is behind.
pub(crate) fn same_protocol(name: &str, far: &Handshake) -> Result<()> {
    let behind = match far.protocol_version.cmp(&ginka_protocol::PROTOCOL_VERSION) {
        std::cmp::Ordering::Equal => return Ok(()),
        std::cmp::Ordering::Less => name,
        std::cmp::Ordering::Greater => "this machine",
    };
    Err(anyhow!(
        "{name} has Ginka {}, which this one cannot talk to; update Ginka on {behind}",
        far.version
    ))
}

fn program() -> std::ffi::OsString {
    std::env::var_os(SSH_BINARY_ENV).unwrap_or_else(|| "ssh".into())
}

/// `argument` as the remote shell reads it back whole.
fn quoted(argument: &str) -> String {
    let plain = !argument.is_empty()
        && argument
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,".contains(c));
    if plain {
        argument.to_string()
    } else {
        format!("'{}'", argument.replace('\'', r"'\''"))
    }
}

/// Read lines until the one that carries the handshake.
///
/// A byte at a time, because everything after that line belongs to the
/// WebSocket and a buffered reader would swallow the start of it.
async fn greeting(stream: &mut (impl AsyncRead + Unpin)) -> Result<Handshake> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    for _ in 0..MAX_PREAMBLE_BYTES {
        if stream.read(&mut byte).await? == 0 {
            return Err(anyhow!("the connection ended before a daemon answered"));
        }
        if byte[0] != b'\n' {
            line.push(byte[0]);
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        if let Some(json) = text.trim_end().strip_prefix(STDIO_PREFIX) {
            return serde_json::from_str(json).context("reading the remote daemon's handshake");
        }
        line.clear();
    }
    Err(anyhow!("the remote shell printed no daemon handshake"))
}

/// The far daemon's socket, carried by an `ssh` process.
///
/// Dropping it ends the process, which is what closes the connection.
pub(crate) struct SshStream {
    stdin: smol::process::ChildStdin,
    stdout: smol::process::ChildStdout,
    _child: smol::process::Child,
    _stderr: Option<smol::Task<()>>,
}

impl AsyncRead for SshStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdout).poll_read(cx, buffer)
    }
}

impl AsyncWrite for SshStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(cx, buffer)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(cx)
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stdin).poll_close(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handshake() -> Handshake {
        Handshake {
            protocol_version: ginka_protocol::PROTOCOL_VERSION,
            port: 4317,
            token: "t0ken".into(),
            pid: 7,
            version: "0.0.0".into(),
            epoch: 1,
        }
    }

    #[test]
    fn a_shell_greeting_is_skipped_and_the_socket_bytes_are_left_alone() {
        let sent = format!(
            "Welcome to gaming-pc\r\n{STDIO_PREFIX}{}\r\nHTTP/1.1 101",
            serde_json::to_string(&handshake()).unwrap()
        );
        let mut stream = futures_lite::io::Cursor::new(sent.into_bytes());
        smol::block_on(async {
            assert_eq!(greeting(&mut stream).await.unwrap(), handshake());
            let mut rest = String::new();
            stream.read_to_string(&mut rest).await.unwrap();
            assert_eq!(rest, "HTTP/1.1 101");
        });
    }

    #[test]
    fn a_connection_that_ends_early_or_never_greets_is_an_error() {
        let mut ended = futures_lite::io::Cursor::new(b"bash: ginka: not found\n".to_vec());
        assert!(smol::block_on(greeting(&mut ended)).is_err());
        let mut endless = futures_lite::io::repeat(b'x');
        assert!(smol::block_on(greeting(&mut endless)).is_err());
    }

    #[test]
    fn a_machine_with_another_ginka_says_which_side_to_update() {
        assert!(same_protocol("pc", &handshake()).is_ok());
        let speaking = |protocol_version| Handshake {
            protocol_version,
            ..handshake()
        };
        let why = |far| same_protocol("pc", &far).unwrap_err().to_string();
        assert!(why(speaking(1)).ends_with("on pc"));
        assert!(why(speaking(u32::MAX)).ends_with("on this machine"));
    }

    #[test]
    fn what_is_run_there_is_one_word_per_argument() {
        assert_eq!(quoted("codex-work"), "codex-work");
        assert_eq!(quoted("a; rm -rf ~"), "'a; rm -rf ~'");
        assert_eq!(quoted("it's"), r"'it'\''s'");
        assert_eq!(quoted(""), "''");
    }

    #[test]
    fn the_destination_cannot_be_read_as_an_option() {
        let host = SshHost {
            name: "pc".into(),
            target: "me@pc".into(),
            ginka: "/opt/ginka".into(),
        };
        let arguments = host.arguments();
        let end = arguments.iter().position(|word| word == "--").unwrap();
        assert_eq!(&arguments[end + 1..], ["me@pc", "/opt/ginka daemon stdio"]);
        assert!(arguments.contains(&"BatchMode=yes".to_string()));
    }
}
