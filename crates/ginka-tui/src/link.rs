//! The connection to the daemon, and the terminal's own input.
//!
//! Both end up in the one channel matcha reads, as [`Event`]s. Sending there
//! ignores a closed channel: it means the client is already leaving.

use crate::app::{Effect, Event};
use futures_util::StreamExt as _;
use ginka_client::{Client, Discovery};
use ginka_protocol::{DaemonEvent, Request, Response, RpcError};
use matcha::Msg;
use matcha::crossterm::event::{Event as Input, EventStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::Sender;

/// How often pushes are handed over: about what a screen can show.
const FRAME: Duration = Duration::from_millis(16);
/// How long between attempts to reach a daemon that went away.
const RETRY: Duration = Duration::from_secs(1);
/// The same for another machine, where each attempt is an `ssh`.
const HOST_RETRY: Duration = Duration::from_secs(10);

/// An event on its way through matcha, which lends messages out rather than
/// handing them over. Transcripts are too large to copy for that.
pub struct Posted(Mutex<Option<Event>>);

impl Posted {
    fn message(event: Event) -> Msg {
        Box::new(Self(Mutex::new(Some(event))))
    }

    /// The event, the first time it is asked for.
    pub fn take(&self) -> Option<Event> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }
}

/// A daemon connection that outlives the sockets under it.
#[derive(Clone)]
pub struct Link {
    discovery: Discovery,
    remote: bool,
    client: Arc<Mutex<Option<Arc<Client>>>>,
    out: Sender<Msg>,
}

impl Link {
    /// A link that is not connected yet; [`Link::pump`] connects it. `remote`
    /// when `discovery` leads to another machine.
    pub fn new(discovery: Discovery, remote: bool, out: Sender<Msg>) -> Self {
        Self {
            discovery,
            remote,
            client: Arc::default(),
            out,
        }
    }

    async fn post(&self, event: Event) {
        self.out.send(Posted::message(event)).await.ok();
    }

    fn set(&self, client: Option<Arc<Client>>) {
        *self
            .client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = client;
    }

    /// Stay connected, and pass on everything the daemon pushes.
    ///
    /// Only `first`, made before the screen was taken over, may have started a
    /// daemon. Reconnecting never does: one that was stopped was stopped on
    /// purpose. Over ssh asking for a connection is what starts one, so there
    /// an announced stop is the end of it.
    pub async fn pump(self, first: Client) {
        let retry = if self.remote { HOST_RETRY } else { RETRY };
        let mut next = Some(first);
        loop {
            let client = match next.take() {
                Some(client) => client,
                None => match self.discovery.connect_existing(None).await {
                    Ok(client) => client,
                    Err(_) => {
                        tokio::time::sleep(retry).await;
                        continue;
                    }
                },
            };
            let client = Arc::new(client);
            self.set(Some(client.clone()));
            self.post(Event::Connected).await;
            let mut stopped = false;
            while let Some(event) = client.next_event().await {
                // What arrived together is drawn together.
                let mut events = vec![event.payload];
                while let Some(event) = client.try_next_event() {
                    events.push(event.payload);
                }
                stopped |= events.contains(&DaemonEvent::Shutdown);
                self.post(Event::Daemon(events)).await;
                tokio::time::sleep(FRAME).await;
            }
            self.set(None);
            self.post(Event::Disconnected { stopped }).await;
            if stopped && self.remote {
                return;
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    async fn request(&self, request: Request) -> Result<Response, RpcError> {
        let client = self
            .client
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match client {
            Some(client) => client.request(request).await,
            None => Err(RpcError::failed(rust_i18n::t!("tui.not_sent").to_string())),
        }
    }

    /// Carry out one effect and post what came of it.
    pub async fn perform(&self, effect: Effect) {
        let event = match effect {
            Effect::Quit => None,
            Effect::LoadSessions => match self
                .request(Request::ListSessions {
                    workspace: None,
                    origin: None,
                })
                .await
            {
                Ok(Response::Sessions { sessions }) => Some(Event::Sessions(sessions)),
                other => failure(other),
            },
            Effect::LoadTranscript { session, after } => {
                let answer = self
                    .request(Request::SessionTranscript {
                        session: session.clone(),
                        after: Some(after),
                        limit: None,
                    })
                    .await;
                let result = match answer {
                    Ok(Response::Transcript { entries }) => Ok(entries),
                    Ok(_) => Err(unexpected()),
                    Err(error) => Err(error.to_string()),
                };
                Some(Event::Transcript { session, result })
            }
            Effect::LoadQueue(session) => match self
                .request(Request::QueuedMessages {
                    session: session.clone(),
                })
                .await
            {
                Ok(Response::QueuedMessages { messages, .. }) => {
                    Some(Event::Queue { session, messages })
                }
                other => failure(other),
            },
            Effect::Send { session, text } => {
                let request = Request::SendMessage {
                    session: session.clone(),
                    text: text.clone(),
                };
                let error = self.request(request).await.err();
                Some(Event::Sent {
                    session,
                    text,
                    error: error.map(|error| error.to_string()),
                })
            }
            Effect::Respond {
                session,
                request_id,
                text,
            } => {
                let request = Request::RespondToAgent {
                    session: session.clone(),
                    request_id,
                    response: text.clone(),
                };
                let error = self.request(request).await.err();
                Some(Event::Sent {
                    session,
                    text,
                    error: error.map(|error| error.to_string()),
                })
            }
            Effect::Cancel(session) => match self.request(Request::CancelSession { session }).await
            {
                Ok(_) => None,
                Err(error) => Some(Event::Failed(error.to_string())),
            },
        };
        if let Some(event) = event {
            self.post(event).await;
        }
    }
}

fn unexpected() -> String {
    rust_i18n::t!("tui.unexpected").to_string()
}

fn failure(answer: Result<Response, RpcError>) -> Option<Event> {
    Some(Event::Failed(match answer {
        Ok(_) => unexpected(),
        Err(error) => error.to_string(),
    }))
}

/// Read keys, pastes and resizes until the terminal goes away.
pub async fn read_input(out: Sender<Msg>) {
    let mut input = EventStream::new();
    while let Some(Ok(event)) = input.next().await {
        let message: Msg = match event {
            Input::Key(key) => Posted::message(Event::Key(key)),
            Input::Paste(text) => Posted::message(Event::Paste(text)),
            // matcha's own type: it sizes its frames by it.
            Input::Resize(columns, rows) => Box::new(matcha::ResizeEvent(columns, rows)),
            _ => continue,
        };
        if out.send(message).await.is_err() {
            return;
        }
    }
    // No terminal, no reader.
    out.send(matcha::quit()).await.ok();
}
