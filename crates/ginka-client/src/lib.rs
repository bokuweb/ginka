//! Client for the Ginka daemon's WebSocket RPC.
//!
//! The GPUI app and the `ginka` CLI both talk to the daemon through this crate
//! and nothing else. That constraint is what makes every UI capability
//! scriptable — see `AGENTS.md` rule 3.
//!
//! [`Discovery`] finds a running daemon — or starts one — and hands back a
//! [`Client`]. A `Client` owns one connection and a task pumping it. Requests are
//! correlated by id, so callers may have several in flight; pushes arrive on a
//! channel whether or not anyone is asking for anything.

#![deny(missing_docs)]

pub mod discovery;
pub mod ssh;

pub use discovery::{DaemonLocation, Discovery};
pub use ssh::SshHost;

use anyhow::{Context, Result, anyhow};
use async_tungstenite::tungstenite::Message;
use async_tungstenite::tungstenite::client::IntoClientRequest;
use async_tungstenite::tungstenite::http::HeaderValue;
use async_tungstenite::tungstenite::protocol::WebSocketConfig;
use futures_util::StreamExt;
use ginka_protocol::envelope::PROTOCOL_VERSION;
use ginka_protocol::model::SessionState;
use ginka_protocol::rpc::{Request, Response};
use ginka_protocol::{
    ClientMessage, DaemonEvent, Handshake, RequestId, RpcError, Seq, ServerMessage,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// One push from the daemon.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// The daemon-wide position of this event. Store it: it is what a
    /// reconnecting client resumes from.
    pub seq: Seq,
    /// What happened.
    pub payload: DaemonEvent,
}

pub mod cursor;

pub use cursor::{Delivery, EventCursor};

/// Where a reconnecting client resumes the event stream from.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResumeCursor {
    /// The last sequence number already seen; replay starts after it.
    pub after: Seq,
}

/// A live connection to the daemon.
///
/// Dropping it closes the connection; the daemon keeps running.
pub struct Client {
    outgoing: async_channel::Sender<ClientMessage>,
    events: async_channel::Receiver<Event>,
    pending: Pending,
    next_id: AtomicU64,
    current_seq: Seq,
    version: String,
    resync_needed: Arc<AtomicBool>,
    /// Dropping the task tears the connection down with the client.
    _pump: smol::Task<()>,
}

/// How often a waiting client looks at the session again.
const WAIT_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// What [`Client::wait_for_session`] came back with.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct WaitOutcome {
    /// Whether the agent stopped working. `false` when the time ran out.
    pub done: bool,
    /// The session as it now is; its state says whether the agent finished,
    /// failed, or is waiting for an answer.
    pub session: ginka_protocol::model::Session,
    /// The last thing the agent said, once it has stopped.
    pub reply: Option<String>,
}

/// The text the agent ended on: everything it said after its last tool call
/// of the current turn, or the nearest text before that when it ended on one.
fn closing_text(entries: &[ginka_protocol::model::TranscriptEntry]) -> Option<String> {
    use ginka_protocol::AgentEvent;
    use ginka_protocol::model::TranscriptPayload;
    let mut said: Vec<&str> = Vec::new();
    for entry in entries.iter().rev() {
        match &entry.payload {
            TranscriptPayload::User { .. } => break,
            TranscriptPayload::Agent {
                event: AgentEvent::TextDelta { text },
            } => said.push(text),
            TranscriptPayload::Agent {
                event: AgentEvent::ToolCall { .. } | AgentEvent::ToolResult { .. },
            } if !said.is_empty() => break,
            _ => {}
        }
    }
    said.reverse();
    let text = said.concat();
    (!text.trim().is_empty()).then(|| text.trim().to_string())
}

/// Requests waiting for an answer, by id.
type Pending = Arc<Mutex<HashMap<RequestId, async_channel::Sender<Result<Response, RpcError>>>>>;

impl Client {
    /// Connect and authenticate.
    ///
    /// `resume_from` replays everything the daemon has published since that
    /// sequence number. Pass `None` on a first connection: a client with no
    /// state wants what happens next, not the backlog of a daemon that has
    /// been running for a week.
    pub async fn connect(handshake: &Handshake, resume_from: Option<Seq>) -> Result<Self> {
        Self::connect_to(
            &handshake.endpoint(),
            &format!("127.0.0.1:{}", handshake.port),
            &handshake.token,
            resume_from,
        )
        .await
    }

    /// Connect to an explicitly addressed daemon.
    ///
    /// Kept within this crate: [`Discovery`] is the policy boundary that
    /// decides whether a published local daemon or an external override wins.
    pub(crate) async fn connect_to(
        endpoint: &str,
        address: &str,
        token: &str,
        resume_from: Option<Seq>,
    ) -> Result<Self> {
        let stream = async_net::TcpStream::connect(address)
            .await
            .with_context(|| format!("connecting to {address}"))?;
        Self::greet(endpoint, token, stream, resume_from).await
    }

    /// Connect to the daemon on another machine, starting one there if there
    /// is none.
    pub(crate) async fn connect_over_ssh(host: &SshHost, resume_from: Option<Seq>) -> Result<Self> {
        let (handshake, stream) = host.open().await?;
        // The one thing that goes wrong between two machines and never on one.
        ssh::same_protocol(&host.name, &handshake)?;
        Self::greet(&handshake.endpoint(), &handshake.token, stream, resume_from)
            .await
            .with_context(|| format!("connecting to the daemon on {}", host.name))
    }

    /// Authenticate over `stream`, which already reaches a daemon.
    async fn greet<S>(
        endpoint: &str,
        token: &str,
        stream: S,
        resume_from: Option<Seq>,
    ) -> Result<Self>
    where
        S: futures_lite::AsyncRead + futures_lite::AsyncWrite + Unpin + Send + 'static,
    {
        let mut request = endpoint
            .into_client_request()
            .context("building the upgrade request")?;
        request.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}"))?,
        );

        let (socket, _) =
            async_tungstenite::client_async_with_config(request, stream, Some(wire_config()))
                .await
                .context("the daemon refused the connection")?;
        let (mut sink, mut incoming) = socket.split();

        // Nothing is asked before the hello: the daemon answers it with the
        // contract it speaks, which run it is, and the position the stream is
        // at. A version mismatch is refused by name rather than half-working.
        sink.send(Message::Text(
            serde_json::to_string(&ClientMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                token: token.to_string(),
            })
            .context("encoding the hello")?
            .into(),
        ))
        .await
        .context("sending the hello")?;

        let (version, current_seq) = match next_message(&mut incoming).await {
            Some(ServerMessage::Welcome {
                protocol_version,
                version,
                epoch: _,
                seq,
            }) => {
                if protocol_version != PROTOCOL_VERSION {
                    return Err(anyhow!(
                        "this build speaks protocol {PROTOCOL_VERSION} and the daemon speaks \
                         {protocol_version}; one of them needs updating"
                    ));
                }
                (version, seq)
            }
            Some(ServerMessage::Rejected { reason }) => {
                return Err(anyhow!("the daemon refused the connection: {reason:?}"));
            }
            other => {
                return Err(anyhow!(
                    "the daemon did not greet the connection: {other:?}"
                ));
            }
        };

        let (outgoing, to_send) = async_channel::unbounded::<ClientMessage>();
        let (event_sender, events) = async_channel::unbounded::<Event>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let resync_needed = Arc::new(AtomicBool::new(false));

        if let Some(after) = resume_from {
            outgoing.send(ClientMessage::Resume { after }).await.ok();
        }

        let pump = {
            let pending = pending.clone();
            let unanswered = pending.clone();
            let resync_needed = resync_needed.clone();
            smol::spawn(async move {
                let writing = async move {
                    while let Ok(message) = to_send.recv().await {
                        let Ok(text) = serde_json::to_string(&message) else {
                            continue;
                        };
                        if futures_util::SinkExt::send(&mut sink, Message::text(text))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                };

                let reading = async move {
                    while let Some(message) = next_message(&mut incoming).await {
                        match message {
                            ServerMessage::Response { id, payload } => {
                                answer(&pending, id, Ok(*payload));
                            }
                            ServerMessage::Error { id, error } => {
                                answer(&pending, id, Err(error));
                            }
                            ServerMessage::Event { seq, payload } => {
                                if event_sender.send(Event { seq, payload }).await.is_err() {
                                    return;
                                }
                            }
                            ServerMessage::Gap { oldest } => {
                                // Everything before `oldest` is gone, so the
                                // client's view is stale in ways it cannot
                                // patch. Say so; re-reading is the caller's.
                                tracing::warn!(oldest, "missed events; a re-read is needed");
                                resync_needed.store(true, Ordering::Relaxed);
                            }
                            ServerMessage::Welcome { .. } | ServerMessage::Rejected { .. } => {}
                        }
                    }
                };

                futures_util::future::select(Box::pin(writing), Box::pin(reading)).await;
                // The connection is over, whichever end closed it: fail
                // everything still waiting rather than leaving a caller
                // blocked forever.
                let waiting: Vec<_> = unanswered
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .drain()
                    .collect();
                for (_, sender) in waiting {
                    sender
                        .send(Err(RpcError::failed("the daemon closed the connection")))
                        .await
                        .ok();
                }
            })
        };

        Ok(Self {
            outgoing,
            events,
            pending,
            next_id: AtomicU64::new(1),
            current_seq,
            version,
            resync_needed,
            _pump: pump,
        })
    }

    /// The daemon's version, from its greeting.
    pub fn daemon_version(&self) -> &str {
        &self.version
    }

    /// Where the daemon's event stream was when this client connected.
    pub fn current_seq(&self) -> Seq {
        self.current_seq
    }

    /// Whether a resume fell outside the daemon's replay window, so this
    /// client's view has to be re-read rather than patched.
    pub fn needs_resync(&self) -> bool {
        self.resync_needed.load(Ordering::Relaxed)
    }

    /// Send a request and wait for its answer.
    ///
    /// Several requests may be in flight at once: each carries an id and the
    /// daemon is free to answer them in any order.
    pub async fn request(&self, request: Request) -> Result<Response, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = async_channel::bounded(1);
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, sender);

        if self
            .outgoing
            .send(ClientMessage::Request {
                id,
                payload: Box::new(request),
            })
            .await
            .is_err()
        {
            self.forget(id);
            return Err(RpcError::failed("the connection to the daemon is closed"));
        }

        match receiver.recv().await {
            Ok(result) => result,
            Err(_) => {
                self.forget(id);
                Err(RpcError::failed("the daemon closed the connection"))
            }
        }
    }

    /// End the connection once what was already asked has been sent. Whoever is
    /// waiting, for an answer or for the next push, is told that it is over.
    pub fn close(&self) {
        self.outgoing.close();
    }

    /// Whether the connection has ended, so that only a new one will do.
    pub fn is_closed(&self) -> bool {
        self.outgoing.is_closed()
    }

    /// What the daemon's machine has to work with.
    pub async fn machine(&self) -> Result<ginka_protocol::model::MachineInfo> {
        match self.request(Request::Machine).await {
            Ok(Response::Machine { machine }) => Ok(machine),
            Ok(_) => Err(anyhow!("the daemon did not describe its machine")),
            Err(error) => Err(anyhow!("{error}")),
        }
    }

    /// Wait until a session's agent is no longer working, for at most
    /// `limit`, and say what became of it.
    ///
    /// An agent that is asking something counts as not working: whoever is
    /// waiting is the one who has to do something about it.
    pub async fn wait_for_session(
        &self,
        session: &ginka_protocol::SessionId,
        limit: std::time::Duration,
    ) -> Result<WaitOutcome> {
        let deadline = std::time::Instant::now() + limit;
        loop {
            let response = self
                .request(Request::ListSessions {
                    workspace: None,
                    origin: None,
                })
                .await
                .map_err(|error| anyhow!("{error}"))?;
            let Response::Sessions { sessions } = response else {
                return Err(anyhow!("the daemon did not list its sessions"));
            };
            let found = sessions
                .into_iter()
                .find(|listed| &listed.id == session)
                .with_context(|| format!("no session {session}"))?;
            let working = matches!(found.state, SessionState::Starting | SessionState::Running);
            if !working || std::time::Instant::now() >= deadline {
                return Ok(WaitOutcome {
                    reply: if working {
                        None
                    } else {
                        self.last_reply(session).await?
                    },
                    done: !working,
                    session: found,
                });
            }
            smol::Timer::after(WAIT_POLL).await;
        }
    }

    /// What a session's agent has said since the last prompt.
    async fn last_reply(&self, session: &ginka_protocol::SessionId) -> Result<Option<String>> {
        let response = self
            .request(Request::SessionTranscriptTail {
                session: session.clone(),
                before: None,
                limit: 5000,
            })
            .await
            .map_err(|error| anyhow!("{error}"))?;
        let Response::Transcript { entries } = response else {
            return Err(anyhow!("the daemon did not answer with a transcript"));
        };
        Ok(closing_text(&entries))
    }

    /// Generate a commit message and wait for the daemon's completed result.
    ///
    /// Use a dedicated connection without another event reader: this consumes
    /// its push stream. A fresh id distinguishes this result from simultaneous
    /// generation by other clients in the same workspace.
    /// Nonempty `paths` describe complete selected files and exclude unrelated
    /// staged work; that scope cannot be combined with `staged`.
    pub async fn generate_commit_message(
        &self,
        workspace: ginka_protocol::WorkspaceId,
        agent: Option<String>,
        staged: bool,
        paths: Vec<String>,
    ) -> Result<String> {
        let events = self.events();
        let generation_id = uuid::Uuid::new_v4().to_string();
        self.request(Request::GenerateCommitMessage {
            workspace: workspace.clone(),
            generation_id: Some(generation_id.clone()),
            agent,
            staged,
            paths,
        })
        .await
        .map_err(|error| anyhow!("{error}"))?;
        loop {
            let event = events
                .recv()
                .await
                .context("the daemon closed the connection before generating a commit message")?;
            if let DaemonEvent::CommitMessageGenerated {
                workspace: done,
                generation_id: completed,
                message,
                error,
            } = event.payload
                && done == workspace
                && completed.as_deref() == Some(generation_id.as_str())
            {
                return message.ok_or_else(|| {
                    anyhow!(error.unwrap_or_else(|| "no message was written".into()))
                });
            }
        }
    }

    /// Ask what the user might say next in `session`, and wait for it. `None`
    /// when nothing clearly follows.
    ///
    /// Use a dedicated connection without another event reader: this consumes
    /// its push stream.
    pub async fn suggest_prompt(
        &self,
        session: ginka_protocol::SessionId,
    ) -> Result<Option<String>> {
        let events = self.events();
        self.request(Request::SuggestPrompt {
            session: session.clone(),
        })
        .await
        .map_err(|error| anyhow!("{error}"))?;
        loop {
            let event = events
                .recv()
                .await
                .context("the daemon closed the connection before suggesting a prompt")?;
            if let DaemonEvent::PromptSuggested {
                session: done,
                text,
                error,
            } = event.payload
                && done == session
            {
                return match error {
                    Some(error) => Err(anyhow!(error)),
                    None => Ok(text),
                };
            }
        }
    }

    /// The next push, waiting for one if none has arrived.
    pub async fn next_event(&self) -> Option<Event> {
        self.events.recv().await.ok()
    }

    /// The next push, if one is already waiting.
    pub fn try_next_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// The channel pushes arrive on, for a caller that wants to select on it.
    pub fn events(&self) -> async_channel::Receiver<Event> {
        self.events.clone()
    }

    fn forget(&self, id: RequestId) {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
    }
}

/// Apply the protocol's message bound to everything received from the daemon.
///
/// The frame cap is raised to the same value as the message cap because one
/// attachment request or image response may legitimately occupy one frame.
fn wire_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES))
        .max_frame_size(Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES))
}

/// Deliver an answer to whoever is waiting for it.
///
/// A missing entry means the caller gave up; that is not an error, and the
/// answer is dropped.
fn answer(pending: &Pending, id: RequestId, result: Result<Response, RpcError>) {
    let sender = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&id);
    if let Some(sender) = sender {
        sender.try_send(result).ok();
    }
}

/// Read frames until one parses as a server message, or the socket ends.
///
/// Non-text frames and frames the daemon sends that this build does not
/// understand are skipped rather than closing the connection: a newer daemon
/// must be able to add a message type without breaking older clients.
async fn next_message<S>(incoming: &mut S) -> Option<ServerMessage>
where
    S: futures_util::Stream<Item = Result<Message, async_tungstenite::tungstenite::Error>> + Unpin,
{
    while let Some(frame) = incoming.next().await {
        let text = match frame {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Binary(bytes)) => String::from_utf8(bytes.to_vec()).ok()?,
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        };
        match serde_json::from_str(&text) {
            Ok(message) => return Some(message),
            Err(error) => {
                tracing::debug!(%error, "ignoring a frame this build does not understand");
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use ginka_protocol::MAX_WIRE_MESSAGE_BYTES;

    #[test]
    fn a_finished_session_is_summed_up_by_what_the_agent_ended_on() {
        use ginka_protocol::AgentEvent;
        use ginka_protocol::model::{TranscriptEntry, TranscriptPayload};
        let entries = |payloads: Vec<TranscriptPayload>| -> Vec<TranscriptEntry> {
            payloads
                .into_iter()
                .zip(1..)
                .map(|(payload, seq)| TranscriptEntry {
                    seq,
                    at: 0,
                    payload,
                })
                .collect()
        };
        let asked = |text: &str| TranscriptPayload::User { text: text.into() };
        let said = |text: &str| TranscriptPayload::Agent {
            event: AgentEvent::TextDelta { text: text.into() },
        };
        let did = || TranscriptPayload::Agent {
            event: AgentEvent::ToolCall {
                activity: ginka_protocol::event::ActivityItem {
                    id: None,
                    kind: ginka_protocol::event::ActivityKind::Command,
                    title: "git push".into(),
                    tasks: None,
                    detail: None,
                    failed: false,
                    complete: false,
                },
            },
        };
        let closing = |payloads| closing_text(&entries(payloads));
        assert_eq!(
            closing(vec![
                asked("a"),
                said("Looking."),
                did(),
                said("All "),
                said("done.")
            ]),
            Some("All done.".into())
        );
        // It ended on a tool: the last thing it said is before that.
        assert_eq!(
            closing(vec![asked("a"), said("Pushing."), did()]),
            Some("Pushing.".into())
        );
        // What it said to an earlier prompt is not an answer to this one.
        assert_eq!(closing(vec![said("Old."), asked("b"), did()]), None);
    }

    fn commit_client(events: Vec<Event>, before_ack: bool) -> Client {
        let (outgoing, requests) = async_channel::unbounded();
        let (pushes, received) = async_channel::unbounded();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let waiting = pending.clone();
        let pump = smol::spawn(async move {
            let ClientMessage::Request { id, payload } = requests.recv().await.unwrap() else {
                panic!("expected a request");
            };
            let Request::GenerateCommitMessage {
                workspace,
                generation_id: Some(generation_id),
                agent: Some(agent),
                staged: false,
                paths,
            } = *payload
            else {
                panic!("expected scoped generation with an id");
            };
            assert_eq!(workspace.0, "comet/harbor");
            assert_eq!(agent, "claude");
            assert_eq!(paths, ["[new].txt"]);
            assert!(uuid::Uuid::parse_str(&generation_id).is_ok());
            if !before_ack {
                answer(&waiting, id, Ok(Response::Ack));
            }
            for mut event in events {
                if let DaemonEvent::CommitMessageGenerated {
                    generation_id: result_id,
                    ..
                } = &mut event.payload
                    && result_id.as_deref() == Some("current")
                {
                    *result_id = Some(generation_id.clone());
                }
                pushes.send(event).await.unwrap();
            }
            if before_ack {
                answer(&waiting, id, Ok(Response::Ack));
            }
        });
        Client {
            outgoing,
            events: received,
            pending,
            next_id: AtomicU64::new(1),
            current_seq: 0,
            version: "test".into(),
            resync_needed: Arc::new(AtomicBool::new(false)),
            _pump: pump,
        }
    }

    fn generated(workspace: &str, message: Option<&str>, error: Option<&str>) -> Event {
        Event {
            seq: 1,
            payload: DaemonEvent::CommitMessageGenerated {
                workspace: ginka_protocol::WorkspaceId(workspace.into()),
                generation_id: Some("current".into()),
                message: message.map(str::to_string),
                error: error.map(str::to_string),
            },
        }
    }

    #[test]
    fn generated_commit_messages_wait_for_the_result_before_or_after_the_ack() {
        smol::block_on(async {
            for before_ack in [true, false] {
                let client = commit_client(
                    vec![
                        generated("another/workspace", Some("Unrelated"), None),
                        {
                            let mut event =
                                generated("comet/harbor", Some("Another client's message"), None);
                            if let DaemonEvent::CommitMessageGenerated { generation_id, .. } =
                                &mut event.payload
                            {
                                *generation_id = Some("foreign".into());
                            }
                            event
                        },
                        {
                            let mut event = generated("comet/harbor", Some("Legacy result"), None);
                            if let DaemonEvent::CommitMessageGenerated { generation_id, .. } =
                                &mut event.payload
                            {
                                *generation_id = None;
                            }
                            event
                        },
                        generated("comet/harbor", Some("Add a parser\n"), None),
                    ],
                    before_ack,
                );
                assert_eq!(
                    client
                        .generate_commit_message(
                            ginka_protocol::WorkspaceId("comet/harbor".into()),
                            Some("claude".into()),
                            false,
                            vec!["[new].txt".into()],
                        )
                        .await
                        .unwrap(),
                    "Add a parser\n"
                );
            }
        });
    }

    #[test]
    fn generated_commit_message_failures_reach_the_caller() {
        smol::block_on(async {
            let client = commit_client(
                vec![generated("comet/harbor", None, Some("nothing to describe"))],
                false,
            );
            let error = client
                .generate_commit_message(
                    ginka_protocol::WorkspaceId("comet/harbor".into()),
                    Some("claude".into()),
                    false,
                    vec!["[new].txt".into()],
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("nothing to describe"));
        });
    }

    #[test]
    fn a_disconnect_does_not_leave_commit_message_generation_waiting() {
        smol::block_on(async {
            let client = commit_client(Vec::new(), false);
            let error = client
                .generate_commit_message(
                    ginka_protocol::WorkspaceId("comet/harbor".into()),
                    Some("claude".into()),
                    false,
                    vec!["[new].txt".into()],
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("closed"));
        });
    }

    #[test]
    fn the_client_bounds_daemon_messages_and_their_frames() {
        let config = wire_config();

        assert_eq!(config.max_message_size, Some(MAX_WIRE_MESSAGE_BYTES));
        assert_eq!(config.max_frame_size, Some(MAX_WIRE_MESSAGE_BYTES));
    }
}
