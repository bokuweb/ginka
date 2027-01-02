//! `ginka tui`: the session list, a conversation and a composer in a terminal.
//!
//! A third client of the daemon beside the window and the command line, and
//! bound by the same rule: it owns no state and has no private path
//! (`AGENTS.md` rules 1 and 3). Closing it, or losing the SSH connection it
//! runs in, stops nothing.
//!
//! [`app`] decides, [`answer`] reads a reply to a question, [`conversation`] and [`composer`] lay out, [`screen`]
//! draws, and [`link`] talks to the daemon. matcha runs the loop between them.

// English is the fallback, as in every crate that shows a string.
rust_i18n::i18n!("../../locales", fallback = "en");

pub mod answer;
pub mod app;
pub mod composer;
pub mod conversation;
pub mod link;
pub mod screen;
pub mod style;
pub mod text;

use anyhow::{Context as _, Result, bail};
use app::{App, Effect, Event};
use ginka_client::Discovery;
use ginka_protocol::SessionId;
use link::{Link, Posted};
use matcha::{AsyncCmd, Cmd, Extensions, InitInput, Model, Msg, Program, ResizeEvent};
use screen::Screen;
use std::fmt::Display;
use std::io::IsTerminal as _;

/// matcha's view of an [`App`].
struct Tui {
    app: App,
    /// The frame for the state as it is, drawn once per update.
    view: String,
}

impl Tui {
    fn step(mut self, event: Event) -> (Self, Option<Cmd>) {
        let effects = self.app.handle(event);
        self.view = self.app.frame().encode();
        if effects.contains(&Effect::Quit) {
            return (self, Some(Cmd::sync(Box::new(matcha::quit))));
        }
        let commands: Vec<_> = effects
            .into_iter()
            .map(|effect| Cmd::r#async(Box::new(move || Box::new(effect))))
            .collect();
        let command = (!commands.is_empty()).then(|| matcha::batch(commands));
        (self, command)
    }
}

#[async_trait::async_trait]
impl Model for Tui {
    fn init(self, input: &InitInput) -> (Self, Option<Cmd>) {
        self.step(Event::Resize(input.size.0, input.size.1))
    }

    fn update(self, message: &Msg) -> (Self, Option<Cmd>) {
        if let Some(ResizeEvent(columns, rows)) = message.downcast_ref() {
            return self.step(Event::Resize(*columns, *rows));
        }
        match message.downcast_ref::<Posted>() {
            Some(posted) => match posted.take() {
                Some(event) => self.step(event),
                None => (self, None),
            },
            None => (self, None),
        }
    }

    async fn execute(extensions: Extensions, AsyncCmd(command): AsyncCmd) -> Option<Cmd> {
        // The result goes back through the link's channel rather than as a
        // command: matcha panics on one that finishes after the loop ended.
        if let Ok(effect) = command().downcast::<Effect>()
            && let Some(link) = extensions.get::<Link>()
        {
            link.perform(*effect).await;
        }
        None
    }

    fn view(&self) -> impl Display {
        &self.view
    }
}

/// Run the terminal client until the reader leaves it.
///
/// Connects first, starting a daemon if there is none, so a failure to is an
/// ordinary error message. `host` is the name of the machine `discovery` leads
/// to, when that is another one. `session` is opened instead of the newest one.
///
/// # Errors
///
/// When stdin or stdout is not a terminal, or no daemon can be reached.
pub fn run(discovery: Discovery, host: Option<&str>, session: Option<String>) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("{}", rust_i18n::t!("tui.no_terminal"));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("starting the terminal client")?;

    let outcome = runtime.block_on(async {
        let client = discovery.connect(None).await?;
        let (out, input) = tokio::sync::mpsc::channel(256);
        let link = Link::new(discovery, host.is_some(), out.clone());
        let mut extensions = Extensions::new();
        extensions.insert(link.clone());

        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            screen::restore();
            previous(info);
        }));

        let model = Tui {
            app: App::new((80, 24), host.map(str::to_string), session.map(SessionId)),
            view: String::new(),
        };
        let program = Program::new_with_terminal(model, extensions, Box::new(Screen::stdout()))
            .with_alt_screen()
            .with_input_receiver(input);
        tokio::spawn(link.pump(client));
        tokio::spawn(link::read_input(out.clone()));
        #[cfg(unix)]
        tokio::spawn(quit_when_asked(out));
        program.start().await
    });
    // A read of the terminal may still be blocked; it is not worth waiting for.
    runtime.shutdown_background();
    outcome
}

/// Leave properly on `SIGTERM`, so the terminal is given back.
#[cfg(unix)]
async fn quit_when_asked(out: tokio::sync::mpsc::Sender<Msg>) {
    use tokio::signal::unix::{SignalKind, signal};
    if let Ok(mut asked) = signal(SignalKind::terminate()) {
        asked.recv().await;
        out.send(matcha::quit()).await.ok();
    }
}
