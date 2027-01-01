//! Handing an API key to the vendor's CLI (`docs/accounts.md` §4.2).
//!
//! Ginka keeps no key. It passes one on, once, by the way the vendor's CLI
//! takes it — never on a command line, where every process could read it —
//! and the CLI stores it where it keeps its own sign-in.

use crate::driver::CommandSpec;
use ginka_protocol::model::ApiKey;
use serde_json::Value;
use std::io::{BufRead as _, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a CLI is given to store a key. Long enough for one that starts
/// for the first time and sets itself up.
const STORE_WITHIN: Duration = Duration::from_secs(30);

/// The longest thing taken for a key. Real ones are a few hundred bytes; a
/// whole file pasted by mistake is not one.
const LONGEST_KEY: usize = 4096;

/// How a provider's CLI takes an API key it is to keep.
#[derive(Debug, Clone)]
pub enum KeyHandover {
    /// A command that reads it from its standard input.
    Stdin(CommandSpec),
    /// A server of the CLI's own, on this machine, started for the one
    /// request and stopped after it.
    Server(KeyServer),
}

/// A CLI's local server, and the request that gives it a key.
#[derive(Debug, Clone)]
pub struct KeyServer {
    /// What starts it. It says where it listens on its standard output.
    pub command: CommandSpec,
    /// The user name it expects.
    pub user: &'static str,
    /// The variable it reads the password it is to expect from.
    pub password_variable: &'static str,
    /// What the key is `PUT` to.
    pub path: &'static str,
    /// The request's body for a key.
    pub body: fn(&str) -> Value,
}

/// The key as it is passed on, or why what was given cannot be one.
pub fn checked(key: &ApiKey) -> Result<ApiKey, String> {
    let key = key.reveal().trim();
    if key.is_empty() {
        return Err("no API key was given".into());
    }
    if key.len() > LONGEST_KEY || !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err("that is not an API key: one is a single word".into());
    }
    Ok(ApiKey::new(key))
}

/// Give `key` to the CLI to keep, under an account's environment. Blocks
/// until the CLI has answered; what it says when it refuses never has the
/// key in it.
pub fn hand_over(
    handover: &KeyHandover,
    env: &[(String, String)],
    key: &ApiKey,
) -> Result<(), String> {
    let outcome = match handover {
        KeyHandover::Stdin(command) => through_stdin(command, env, key),
        KeyHandover::Server(server) => through_server(server, env, key),
    };
    outcome.map_err(|said| said.replace(key.reveal(), "…"))
}

/// Have a CLI forget what an account is signed in with, for a login whose
/// key is not in the directory about to be deleted.
pub fn sign_out(command: &CommandSpec, env: &[(String, String)]) -> Result<(), String> {
    finished(Running::start(command, env, Stdio::null())?)
        .map_err(|why| format!("{} did not sign out: {why}", command.program))
}

/// A CLI that was started, and stopped with everything it started itself: an
/// agent installed from npm is a script that starts the real program.
struct Running(Child);

impl Running {
    fn start(
        command: &CommandSpec,
        env: &[(String, String)],
        stdin: Stdio,
    ) -> Result<Self, String> {
        let mut process = Command::new(&command.program);
        process.args(&command.args);
        crate::agent::sanitize(&mut process);
        for (name, value) in command.env.iter().chain(env) {
            process.env(name, value);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            process.process_group(0);
        }
        process
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map(Self)
            .map_err(|error| format!("could not start {}: {error}", command.program))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            crate::agent::stop_process_tree(self.0.id());
            let deadline = Instant::now() + Duration::from_secs(2);
            while matches!(self.0.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Everything a stream says, read on a thread of its own so that a full pipe
/// never stops the CLI.
fn said(stream: Option<impl std::io::Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        if let Some(stream) = stream {
            let _ = stream.take(64 * 1024).read_to_end(&mut text);
        }
        let _ = sender.send(String::from_utf8_lossy(&text).trim().to_string());
    });
    receiver
}

fn through_stdin(
    command: &CommandSpec,
    env: &[(String, String)],
    key: &ApiKey,
) -> Result<(), String> {
    let mut running = Running::start(command, env, Stdio::piped())?;
    if let Some(mut stdin) = running.0.stdin.take() {
        // One that exits without reading says why itself.
        let _ = writeln!(stdin, "{}", key.reveal());
    }
    finished(running).map_err(|why| format!("{} did not take the key: {why}", command.program))
}

/// Wait for a CLI to exit, or say why it did not do what it was asked.
fn finished(mut running: Running) -> Result<(), String> {
    let output = said(running.0.stdout.take());
    let errors = said(running.0.stderr.take());
    let deadline = Instant::now() + STORE_WITHIN;
    let status = loop {
        match running.0.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => return Err("it gave no answer in time".into()),
            Err(error) => return Err(error.to_string()),
        }
    };
    if status.success() {
        return Ok(());
    }
    let wait = Duration::from_secs(1);
    Err([errors, output]
        .iter()
        .filter_map(|said| said.recv_timeout(wait).ok())
        .find(|said| !said.is_empty())
        .unwrap_or_else(|| format!("it exited with {status}")))
}

fn through_server(
    server: &KeyServer,
    env: &[(String, String)],
    key: &ApiKey,
) -> Result<(), String> {
    let program = &server.command.program;
    // A password of its own, so that no other program here can use the
    // server while it is up.
    let password = uuid::Uuid::new_v4().simple().to_string();
    let mut env = env.to_vec();
    env.push((server.password_variable.to_string(), password.clone()));
    let mut running = Running::start(&server.command, &env, Stdio::null())?;
    let errors = said(running.0.stderr.take());
    let address = listening_at(&mut running).ok_or_else(|| {
        match errors.recv_timeout(Duration::from_millis(200)) {
            Ok(why) if !why.is_empty() => format!("{program} did not take the key: {why}"),
            _ => format!("{program} did not start in time to take the key"),
        }
    })?;

    use base64::Engine as _;
    let login =
        base64::engine::general_purpose::STANDARD.encode(format!("{}:{password}", server.user));
    // Straight to this machine: a proxy the environment names has no
    // business with a key.
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(STORE_WITHIN))
            .build(),
    );
    agent
        .put(format!("{address}{}", server.path))
        .header("authorization", format!("Basic {login}"))
        .send_json((server.body)(key.reveal()))
        .map(|_| ())
        .map_err(|error| format!("{program} did not take the key: {error}"))
}

/// Where a server says it listens: the first address of this machine on its
/// standard output. What it says afterwards is read and dropped.
fn listening_at(running: &mut Running) -> Option<String> {
    let stdout = running.0.stdout.take()?;
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let _ = sender.send(line);
        }
    });
    let deadline = Instant::now() + STORE_WITHIN;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        if let Some(address) = local_address(&lines.recv_timeout(left).ok()?) {
            return Some(address);
        }
    }
}

/// `http://127.0.0.1:<port>` in a line, and no other host: the key goes
/// nowhere but to this machine.
fn local_address(line: &str) -> Option<String> {
    const HOST: &str = "http://127.0.0.1:";
    let rest = &line[line.find(HOST)? + HOST.len()..];
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let port: u16 = rest[..digits].parse().ok()?;
    Some(format!("{HOST}{port}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str) -> CommandSpec {
        CommandSpec::new("sh").arg("-c").arg(script)
    }

    #[test]
    fn a_key_is_one_word_and_is_trimmed() {
        assert_eq!(
            checked(&ApiKey::new("  sk-abc\n")).unwrap().reveal(),
            "sk-abc"
        );
        for not_one in ["", " \n", "sk-a sk-b", "sk-a\nsk-b", "ｓｋ"] {
            assert!(checked(&ApiKey::new(not_one)).is_err(), "{not_one:?}");
        }
        assert!(checked(&ApiKey::new("x".repeat(LONGEST_KEY + 1))).is_err());
    }

    #[test]
    fn a_command_reads_the_key_from_its_input_in_the_accounts_environment() {
        let home = tempfile::tempdir().unwrap();
        let env = [("KEY_HOME".to_string(), home.path().display().to_string())];
        hand_over(
            &KeyHandover::Stdin(shell("read key; printf %s \"$key\" > \"$KEY_HOME/key\"")),
            &env,
            &ApiKey::new("sk-abc"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(home.path().join("key")).unwrap(),
            "sk-abc"
        );
    }

    #[test]
    fn a_refusal_says_why_without_the_key() {
        let said = hand_over(
            &KeyHandover::Stdin(shell("read key; echo \"cannot store $key\" >&2; exit 1")),
            &[],
            &ApiKey::new("sk-abc"),
        )
        .unwrap_err();
        assert!(said.contains("cannot store …"), "{said}");
        assert!(!said.contains("sk-abc"), "{said}");
        // One that is not there, and one that ends before it reads.
        let missing = KeyHandover::Stdin(CommandSpec::new("/nowhere/agent"));
        assert!(hand_over(&missing, &[], &ApiKey::new("k")).is_err());
        let early = KeyHandover::Stdin(shell("exit 3"));
        assert!(hand_over(&early, &[], &ApiKey::new("k")).is_err());
    }

    #[test]
    fn only_this_machine_is_an_address_a_key_goes_to() {
        assert_eq!(
            local_address("server listening on http://127.0.0.1:4096"),
            Some("http://127.0.0.1:4096".into())
        );
        assert_eq!(
            local_address("at http://127.0.0.1:80@evil.example/"),
            Some("http://127.0.0.1:80".into())
        );
        assert_eq!(local_address("http://example.com:80"), None);
        assert_eq!(local_address("http://127.0.0.1:"), None);
        assert_eq!(local_address("starting"), None);
    }

    /// A server that is a `listener` of this test, announced by a script
    /// that stays up as a real one does.
    #[test]
    fn a_server_is_given_the_key_with_its_password_and_then_stopped() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let home = tempfile::tempdir().unwrap();
        let noted = home.path().join("noted");
        let asked = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !String::from_utf8_lossy(&request).contains("sk-abc") {
                let read = stream.read(&mut buffer).unwrap();
                assert!(read > 0, "the request ended without the key");
                request.extend_from_slice(&buffer[..read]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 4\r\n\r\ntrue")
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        let server = KeyServer {
            command: shell(&format!(
                "printf '%s %s' \"$$\" \"$SECRET\" > '{}'; echo warming up; \
                 echo 'listening on http://127.0.0.1:{port}'; exec sleep 60",
                noted.display()
            )),
            user: "agent",
            password_variable: "SECRET",
            path: "/auth/openai",
            body: |key| serde_json::json!({"key": key}),
        };
        hand_over(&KeyHandover::Server(server), &[], &ApiKey::new("sk-abc")).unwrap();

        let request = asked.join().unwrap();
        assert!(request.starts_with("PUT /auth/openai "), "{request}");
        let noted = std::fs::read_to_string(noted).unwrap();
        let (pid, password) = noted.split_once(' ').unwrap();
        use base64::Engine as _;
        let login = base64::engine::general_purpose::STANDARD.encode(format!("agent:{password}"));
        assert!(request.contains(&format!("Basic {login}")), "{request}");
        let alive = Command::new("kill").args(["-0", pid]).output().unwrap();
        assert!(!alive.status.success(), "the server was left running");
    }
}
