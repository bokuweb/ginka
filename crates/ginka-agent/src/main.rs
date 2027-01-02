//! The `ginka-agent` binary.
//!
//! `ginka-agent acp` is the agent, for a client to start. The rest is its
//! login: `login --with-api-key` reads a key from standard input, `status`
//! says whether there is one, and `logout` forgets it.

use anyhow::{Result, bail};
use ginka_agent::acp::{Setup, serve};
use ginka_agent::key::{Key, KeyStore};
use ginka_agent::tools::{Access, Running};
use std::io::{Read as _, Write as _};

const USAGE: &str = "\
Usage: ginka-agent <command>

  acp [--access read-only|ask|auto|full]   Serve the Agent Client Protocol on stdio
  login --with-api-key                Keep the OpenAI API key read from stdin
  status                              Say whether there is a key
  logout                              Forget the key
  --version                           Print the version";

fn main() {
    if let Err(error) = run() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let keys = || ginka_agent::home().map(|home| KeyStore::for_home(&home));
    match arguments[..] {
        ["--version" | "-V"] => println!("ginka-agent {}", env!("CARGO_PKG_VERSION")),
        ["--help" | "-h"] => println!("{USAGE}"),
        ["acp"] => acp(Access::Ask)?,
        ["acp", "--access", mode] => match Access::parse(mode) {
            Some(access) => acp(access)?,
            None => bail!("there is no access mode {mode}"),
        },
        ["login", "--with-api-key"] => {
            let mut text = String::new();
            std::io::stdin().take(4096).read_to_string(&mut text)?;
            keys()?.save(&Key::new(&text)?)?;
            println!("Signed in with an API key");
        }
        ["status"] => println!(
            "{}",
            if keys()?.load()?.is_some() {
                "Signed in with an API key"
            } else {
                "Not signed in"
            }
        ),
        ["logout"] => {
            keys()?.clear()?;
            println!("Not signed in");
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

fn acp(access: Access) -> Result<()> {
    let home = ginka_agent::home()?;
    let setup = Setup {
        keys: KeyStore::for_home(&home),
        home,
        base: std::env::var(ginka_agent::openai::BASE_URL_VARIABLE).ok(),
        access,
    };
    let (output, mut lines) = tokio::sync::mpsc::unbounded_channel::<String>();
    // A thread of its own: a client that stops reading stops nothing else.
    let writer = std::thread::spawn(move || {
        let mut stdout = std::io::stdout().lock();
        while let Some(line) = lines.blocking_recv() {
            if writeln!(stdout, "{line}")
                .and_then(|()| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let running = Running::default();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let served = runtime.block_on(async {
        let input = tokio::io::BufReader::new(tokio::io::stdin());
        tokio::select! {
            served = serve(setup, input, output, running.clone()) => served,
            () = told_to_stop() => {
                // Commands lead groups of their own, which the signal that
                // came to this one's did not reach.
                running.stop();
                std::process::exit(143);
            }
        }
    });
    running.finish();
    // A read of standard input cannot be interrupted; do not wait for one.
    runtime.shutdown_background();
    let _ = writer.join();
    Ok(served?)
}

/// Wait to be asked to stop, which is how the daemon cancels a turn.
async fn told_to_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let (Ok(mut terminate), Ok(mut interrupt)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            return;
        }
    }
    std::future::pending::<()>().await;
}
