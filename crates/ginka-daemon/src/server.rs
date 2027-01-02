//! The WebSocket RPC server.
//!
//! Loopback only, bearer-token authenticated, one JSON frame per message. The
//! server decides nothing: it authenticates, frames, sequences and hands the
//! request to `ginka-core`'s `Service`.
//!
//! Concurrency is per connection. Requests from one client are handled on the
//! blocking pool — git shells out and SQLite is synchronous — while the
//! connection's writer keeps draining pushes, so a slow `git status` cannot
//! stall the event stream.

use crate::handshake;
use crate::hub::Hub;
use anyhow::{Context, Result};
use async_tungstenite::WebSocketStream;
use async_tungstenite::tungstenite::Message;
use async_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as HandshakeRequest, Response as HandshakeResponse,
};
use async_tungstenite::tungstenite::http::StatusCode;
use async_tungstenite::tungstenite::protocol::WebSocketConfig;
use futures_util::StreamExt;
use ginka_core::Paths;
use ginka_core::service::Service;
use ginka_core::settings::DaemonSettings;
use ginka_protocol::{
    ClientMessage, DaemonEvent, Handshake, RpcError, ServerMessage, rpc::Request,
};
use std::sync::{Arc, Mutex};

/// How long a stopping daemon waits for its connections to flush.
///
/// Bounded: a client that has stopped reading its socket must not be able to
/// keep the daemon alive. The ordering is what makes the wait correct; this is
/// only the limit on how long correctness is worth waiting for.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How many events the daemon keeps for reconnecting clients.
///
/// A client that has been away longer than this re-reads instead of patching.
/// Sized for a UI that was closed for a few minutes of agent output, not for
/// one that was closed overnight.
const EVENT_WINDOW: usize = 4096;

/// A bound, published daemon that has not started accepting yet.
pub struct Daemon {
    listener: async_net::TcpListener,
    hub: Arc<Hub>,
    service: Arc<Mutex<Service>>,
    handshake: Handshake,
    paths: Paths,
    /// Connections that have not finished writing yet.
    live: Arc<std::sync::atomic::AtomicUsize>,
    /// How often worktrees are reconciled against git.
    sync_every: std::time::Duration,
    /// How often each workspace's git status is re-read.
    status_every: std::time::Duration,
}

/// Stop a daemon from an older build that is still serving this state
/// directory, and say whether it has gone.
///
/// Only an older one: this daemon holds the lock by now, so the other is
/// from a build before it, and no client of this build can talk to it. One
/// with the same protocol or a newer one is left alone.
fn retire_older(existing: &Handshake) -> bool {
    if existing.protocol_version >= ginka_protocol::envelope::PROTOCOL_VERSION {
        return false;
    }
    tracing::info!(
        pid = existing.pid,
        protocol = existing.protocol_version,
        "stopping a daemon from an older build"
    );
    for signal in ["TERM", "KILL"] {
        let _ = std::process::Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(existing.pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if !is_listening(existing.port) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    !is_listening(existing.port)
}

/// Fetch the public rate table if the service says it is due, without
/// holding the service while the network answers.
async fn refresh_rates(service: &Arc<Mutex<Service>>) {
    let service = service.clone();
    smol::unblock(move || {
        let now = chrono_now();
        let due = service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rates_due(now);
        let Some(path) = due else {
            return;
        };
        let rates = ginka_core::usage::pricing::refresh(&path, now, || {
            let body = ureq::get(ginka_core::usage::pricing::PUBLISHED_RATES_URL)
                .call()?
                .body_mut()
                .with_config()
                .limit(32 * 1024 * 1024)
                .read_to_string()?;
            Ok(body)
        });
        service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_rates(rates);
    })
    .await;
}

/// Read each project's pull requests with `gh` and keep what each workspace's
/// branch has. The service is held only to plan and to keep the answer —
/// never across the network, which would stall every request behind it.
///
/// A machine without `gh`, or one not signed in, reads nothing and says so
/// only in the debug log: pull requests are an extra, not a requirement.
async fn poll_pull_requests(service: &Arc<Mutex<Service>>) {
    let service = service.clone();
    smol::unblock(move || {
        let plans = service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pull_request_plan();
        for plan in plans {
            // Asked each time: a remote is often added after the project was.
            if !ginka_core::git::has_origin(&plan.root) {
                continue;
            }
            let listed = match ginka_core::git::pull_requests(&plan.root) {
                Ok(listed) => listed,
                Err(error) => {
                    tracing::debug!(%error, root = %plan.root.display(), "could not read pull requests");
                    continue;
                }
            };
            let found = plan
                .branches
                .into_iter()
                .map(|(workspace, branch)| {
                    let pull_request = ginka_core::git::pull_request_for(&listed, &branch);
                    (workspace, pull_request)
                })
                .collect();
            service
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_pull_requests(found);
        }
    })
    .await;
}

/// Read what agents run outside Ginka spent from their vendors' logs, holding
/// the service only to plan and to keep what was read — never while files are
/// read, which on a first scan is every session on the machine.
async fn scan_vendor_logs(service: &Arc<Mutex<Service>>) {
    let service = service.clone();
    smol::unblock(move || {
        let (roots, marks) = service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .outside_scan_plan();
        let (records, moved) = ginka_core::usage::scan::collect(&roots, &marks);
        let added = service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_outside(&records, &moved);
        if added > 0 {
            tracing::debug!(added, "read usage from vendor logs");
        }
    })
    .await;
}

/// Bring similarity search up to date where that is due, on a thread of its
/// own: the first time takes minutes, and the service is held only to ask
/// where the projects are.
fn tend_similar(service: &Arc<Mutex<Service>>) {
    let similar = service.lock().unwrap_or_else(|e| e.into_inner()).similar();
    if !similar.due() {
        return;
    }
    let service = service.clone();
    smol::unblock(move || {
        similar.tend(|| {
            service
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .similar_roots()
        });
    })
    .detach();
}

/// Unix seconds now.
fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

impl Daemon {
    /// Bind a loopback port, open the database and publish the handshake file.
    ///
    /// Binding before serving is what lets a caller — the test suite, or a
    /// client that spawned this daemon — know the port without racing the
    /// accept loop. A `port` of 0 in the settings asks the OS for a free one.
    pub fn bind(paths: Paths, settings: DaemonSettings) -> Result<Self> {
        paths.ensure()?;
        let handshake_path = paths.daemon_handshake();
        if let Some(existing) = handshake::read(&handshake_path)
            && is_listening(existing.port)
            && !retire_older(&existing)
        {
            anyhow::bail!(
                "a daemon is already running (pid {}) on port {}",
                existing.pid,
                existing.port
            );
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", settings.port))
            .with_context(|| format!("binding 127.0.0.1:{}", settings.port))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let listener = async_net::TcpListener::try_from(listener)?;

        let epoch = ginka_core::daemon::new_epoch();
        let handshake = Handshake {
            protocol_version: ginka_protocol::envelope::PROTOCOL_VERSION,
            port,
            // A v4 uuid is 122 bits of randomness from the OS; the token only
            // has to be unguessable by another local process.
            token: uuid::Uuid::new_v4().simple().to_string(),
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            epoch,
        };

        let hub = Arc::new(Hub::new(EVENT_WINDOW));
        let service = Service::open(paths.clone(), hub.clone())?
            .with_settings_drivers()
            .with_model_discovery();
        let service = Arc::new(Mutex::new(service));
        // A connector that is written down is hosted, running or not: one
        // that is not running still answers `ginka slack status` with why
        // (`docs/connectors.md` §2).
        if settings.connectors.slack.is_some() {
            let connector = crate::connectors::SlackConnector::start(
                &paths,
                &settings,
                hub.clone(),
                service.clone(),
            )?;
            service
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .register_connector(connector);
        }
        handshake::write(&handshake_path, &handshake)?;

        Ok(Self {
            listener,
            hub,
            service,
            handshake,
            paths,
            live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sync_every: std::time::Duration::from_secs(settings.sync_interval_secs.max(1)),
            status_every: std::time::Duration::from_secs(settings.status_poll_secs.max(1)),
        })
    }

    /// The port and token clients need to connect.
    pub fn handshake(&self) -> Handshake {
        self.handshake.clone()
    }

    /// Accept connections until a client asks the daemon to stop.
    ///
    /// The handshake file is removed on the way out, so nothing is left
    /// pointing at a dead port.
    pub async fn serve(self) -> Result<()> {
        // Subscribed before the first connection is accepted: the shutdown
        // event is published on the request path, and a subscription created
        // later would miss it.
        let shutdown = self.hub.subscribe();
        let handshake_path = self.paths.daemon_handshake();
        tracing::info!(port = self.handshake.port, "daemon listening");

        let accepting = async {
            loop {
                match self.listener.accept().await {
                    Ok((stream, peer)) => {
                        let connection = Connection {
                            hub: self.hub.clone(),
                            service: self.service.clone(),
                            token: self.handshake.token.clone(),
                            version: self.handshake.version.clone(),
                            epoch: self.handshake.epoch,
                        };
                        let live = self.live.clone();
                        live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        smol::spawn(async move {
                            if let Err(error) = connection.serve(stream).await {
                                tracing::debug!(%peer, %error, "connection closed");
                            }
                            live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        })
                        .detach();
                    }
                    Err(error) => {
                        tracing::warn!(%error, "accept failed");
                        return;
                    }
                }
            }
        };

        // The daemon's own clock. A worktree added with the user's own git, a
        // branch that has moved, work left uncommitted -- every window wants
        // to know, and having each of them poll for it is the same work done
        // once per window.
        let watching = {
            let service = self.service.clone();
            let sync_every = self.sync_every;
            let status_every = self.status_every;
            async move {
                let mut next_sync = std::time::Instant::now() + sync_every;
                let mut next_status = std::time::Instant::now();
                // Often enough that a job due on the minute fires within it.
                let cron_every = std::time::Duration::from_secs(20);
                let mut next_cron = std::time::Instant::now() + cron_every;
                // Asked hourly; the service says whether a day has passed.
                // Not at once: a daemon that starts and stops again — a
                // test, a version swap — has no use for prices.
                let rates_every = std::time::Duration::from_secs(3_600);
                let mut next_rates = std::time::Instant::now() + std::time::Duration::from_secs(60);
                // The vendors' logs grow as their agents work; every few
                // minutes is soon enough for a report.
                let scan_every = std::time::Duration::from_secs(300);
                let mut next_scan = std::time::Instant::now() + std::time::Duration::from_secs(90);
                // One `gh` call per project. A pull request is opened, merged
                // or closed on a scale of minutes; asking more often only
                // spends the reader's API allowance.
                let pulls_every = std::time::Duration::from_secs(120);
                let mut next_pulls = std::time::Instant::now() + std::time::Duration::from_secs(5);
                // The rule counts in days, and looking takes a `git status`
                // in each folder that is due. Not at once, so a folder is
                // not gone before a window has even opened.
                let cleanup_every = std::time::Duration::from_secs(3_600);
                let mut next_cleanup =
                    std::time::Instant::now() + std::time::Duration::from_secs(300);
                // Only asks whether there is something to read; how often that
                // is, similarity search says itself.
                let similar_every = std::time::Duration::from_secs(10);
                let mut next_similar = std::time::Instant::now() + similar_every;
                loop {
                    let now = std::time::Instant::now();
                    let wake = next_sync
                        .min(next_status)
                        .min(next_cron)
                        .min(next_rates)
                        .min(next_scan)
                        .min(next_pulls)
                        .min(next_cleanup)
                        .min(next_similar);
                    if wake > now {
                        smol::Timer::at(wake).await;
                    }
                    let now = std::time::Instant::now();
                    let (sync, status) = (now >= next_sync, now >= next_status);
                    let cron = now >= next_cron;
                    if now >= next_rates {
                        next_rates = now + rates_every;
                        refresh_rates(&service).await;
                    }
                    if now >= next_scan {
                        next_scan = now + scan_every;
                        scan_vendor_logs(&service).await;
                    }
                    if now >= next_cleanup {
                        next_cleanup = now + cleanup_every;
                        // On its own: deleting a large folder takes as long
                        // as the disk does, and the beats go on meanwhile.
                        let service = service.clone();
                        smol::unblock(move || {
                            ginka_core::service::clean_up_shared(&service, chrono_now());
                        })
                        .detach();
                    }
                    if now >= next_similar {
                        next_similar = now + similar_every;
                        tend_similar(&service);
                    }
                    if now >= next_pulls {
                        next_pulls = now + pulls_every;
                        poll_pull_requests(&service).await;
                    }
                    if cron {
                        next_cron = now + cron_every;
                    }
                    if sync {
                        next_sync = now + sync_every;
                    }
                    if status {
                        next_status = now + status_every;
                    }
                    // git shells out, so this goes to the blocking pool rather
                    // than holding the executor a request is being served on.
                    let service = service.clone();
                    smol::unblock(move || {
                        let due = {
                            let mut service = service.lock().unwrap_or_else(|e| e.into_inner());
                            if sync {
                                // A settings file edited by hand is read on the
                                // same beat as the worktrees.
                                service.reload_settings_if_changed();
                                service.sync();
                            }
                            if cron {
                                service.resume_limited_queues(chrono_now());
                                service.wake_due(chrono_now());
                                service.archive_due(chrono_now());
                                service.take_due_cron_now()
                            } else {
                                Vec::new()
                            }
                        };
                        // A `git status` per worktree, read without the
                        // service held.
                        if status {
                            ginka_core::service::poll_statuses_shared(&service);
                        }
                        // A precheck can take up to a minute; requests are
                        // served meanwhile, and the lock is taken back only
                        // to fire.
                        for job in &due {
                            let verdict = job.precheck();
                            service
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .fire_due_cron(job, verdict);
                        }
                    })
                    .await;
                }
            }
        };

        let stopping = async {
            while let Some(entry) = shutdown.next().await {
                if entry.event == DaemonEvent::Shutdown {
                    return;
                }
            }
        };

        // `pkill ginka-daemon`, a logout, a machine shutting down. Without
        // this the daemon dies where it stands and leaves a handshake file
        // pointing at a port nothing answers.
        let signalled = async {
            match async_signal::Signals::new([
                async_signal::Signal::Term,
                async_signal::Signal::Int,
                async_signal::Signal::Hup,
            ]) {
                Ok(mut signals) => {
                    if let Some(Ok(signal)) = signals.next().await {
                        tracing::info!(?signal, "stopping on a signal");
                    }
                }
                Err(error) => {
                    // Without a handler the default disposition still applies,
                    // so the daemon stops -- just not tidily.
                    tracing::warn!(%error, "could not listen for signals");
                    std::future::pending::<()>().await;
                }
            }
        };

        // A beat of its own: each watched pull request is several calls to
        // `gh`, and a scheduled job should not wait behind them.
        let watching_pulls = {
            let service = self.service.clone();
            async move {
                loop {
                    smol::Timer::after(std::time::Duration::from_secs(60)).await;
                    let service = service.clone();
                    smol::unblock(move || ginka_core::service::poll_watches_shared(&service)).await;
                }
            }
        };
        let watching = futures_util::future::join(watching, watching_pulls);

        futures_util::future::select(
            futures_util::future::select(Box::pin(accepting), Box::pin(watching)),
            futures_util::future::select(Box::pin(stopping), Box::pin(signalled)),
        )
        .await;

        // Agents and shells run in process groups of their own: nothing ends
        // them when this process does.
        let stopped = self
            .service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop_everything();
        if stopped > 0 {
            tracing::info!(stopped, "stopped the agents still running");
        }

        // Closing the event streams ends every connection's pump, which closes
        // its write queue, which lets the writer flush what is already in it.
        // Then wait for those writers: the client that asked the daemon to stop
        // is owed the answer, and a daemon that exits first hands it a closed
        // connection instead.
        self.hub.close();
        let deadline = std::time::Instant::now() + SHUTDOWN_GRACE;
        while self.live.load(std::sync::atomic::Ordering::SeqCst) > 0
            && std::time::Instant::now() < deadline
        {
            smol::Timer::after(std::time::Duration::from_millis(5)).await;
        }

        handshake::remove(&handshake_path)?;
        tracing::info!("daemon stopped");
        Ok(())
    }
}

/// Whether an `Authorization` header carries the daemon's bearer token,
/// compared without leaking in timing how much of it was right
/// ([`ginka_core::daemon::token_matches`]).
fn bearer_matches(token: &str, header: &str) -> bool {
    header
        .strip_prefix("Bearer ")
        .is_some_and(|presented| ginka_core::daemon::token_matches(token, presented))
}

/// Dig the request id out of a frame that would not parse.
///
/// Only the id is wanted, and only well enough to answer: a frame that has no
/// readable id gets 0, which is the "nobody is waiting for this" id.
fn recover_request_id(text: &str) -> ginka_protocol::RequestId {
    #[derive(serde::Deserialize)]
    struct JustTheId {
        id: Option<ginka_protocol::RequestId>,
    }
    serde_json::from_str::<JustTheId>(text)
        .ok()
        .and_then(|frame| frame.id)
        .unwrap_or(0)
}

/// Whether something is accepting connections on a loopback port.
///
/// This is how a stale handshake file is told from a live daemon: probing the
/// pid would say only that *a* process exists, and pids are reused.
fn is_listening(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(200),
    )
    .is_ok()
}

/// What one client frame produced.
struct Dispatched {
    /// What to answer with, in order.
    messages: Vec<ServerMessage>,
    /// Whether this frame asked the daemon to stop, in which case the
    /// connection ends once these have been queued.
    stop: bool,
}

impl Dispatched {
    /// One message, and nothing else to do.
    fn just(message: ServerMessage) -> Self {
        Self {
            messages: vec![message],
            stop: false,
        }
    }
}

/// One client connection.
struct Connection {
    hub: Arc<Hub>,
    service: Arc<Mutex<Service>>,
    token: String,
    version: String,
    /// This daemon run, which a client compares against the cursor it stored.
    epoch: u64,
}

impl Connection {
    async fn serve(self, stream: async_net::TcpStream) -> Result<()> {
        let socket = self.accept(stream).await?;
        let (mut sink, mut incoming) = socket.split();

        // Everything written to the socket goes through one channel, so the
        // reader and the event pump never interleave halves of a frame.
        let (outbound, to_write) = async_channel::unbounded::<ServerMessage>();
        let events = self.hub.subscribe();

        let writing = async move {
            while let Ok(message) = to_write.recv().await {
                let text = match serde_json::to_string(&message) {
                    Ok(text) => text,
                    Err(error) => {
                        tracing::error!(%error, "a server message would not serialize");
                        continue;
                    }
                };
                if sink.send(Message::text(text)).await.is_err() {
                    return;
                }
            }
        };

        // Spawned rather than raced with the reader: the queue is closed by
        // whoever is still putting things in it, and that is the reader. A
        // pusher that closed it could do so between the reader handling a
        // request and queueing the answer to it, which is exactly how the
        // reply to `daemon stop` went missing.
        let pushing = smol::spawn({
            let outbound = outbound.clone();
            async move {
                while let Some(entry) = events.next().await {
                    let message = ServerMessage::Event {
                        seq: entry.seq,
                        payload: entry.event,
                    };
                    if outbound.send(message).await.is_err() {
                        return;
                    }
                }
            }
        });

        let reading = async {
            while let Some(frame) = incoming.next().await {
                let text = match frame {
                    Ok(Message::Text(text)) => text.to_string(),
                    Ok(Message::Binary(bytes)) => match String::from_utf8(bytes.to_vec()) {
                        Ok(text) => text,
                        Err(_) => continue,
                    },
                    Ok(Message::Close(_)) | Err(_) => return,
                    // Ping/Pong are answered by the library.
                    Ok(_) => continue,
                };
                let dispatched = self.dispatch(&text).await;
                for message in dispatched.messages {
                    if outbound.send(message).await.is_err() {
                        return;
                    }
                }
                // The client asked the daemon to stop, and has been answered.
                // Ending here is what lets the writer flush that answer before
                // the process goes.
                if dispatched.stop {
                    return;
                }
            }
        };

        // The writer is the one that decides when this connection is over.
        // The reader stops first — the client went away, or it asked the
        // daemon to stop and has been answered — and closing the queue then
        // lets the writer drain what is already in it. Without that ordering
        // the answer to `daemon stop` is written into a socket that has
        // already been torn down, and the client sees a closed connection
        // instead of its reply.
        let feeding = async {
            reading.await;
            outbound.close();
        };
        futures_util::future::join(Box::pin(feeding), Box::pin(writing)).await;
        // Nothing left to push into.
        drop(pushing);
        Ok(())
    }

    /// Complete the WebSocket upgrade, refusing anything without the token.
    // The callback's `Result<Response, ErrorResponse>` is tungstenite's
    // signature, so the size of the error variant is not ours to choose.
    #[allow(clippy::result_large_err)]
    async fn accept(
        &self,
        stream: async_net::TcpStream,
    ) -> Result<WebSocketStream<async_net::TcpStream>> {
        let token = self.token.clone();
        let socket = async_tungstenite::accept_hdr_async_with_config(
            stream,
            move |request: &HandshakeRequest, response: HandshakeResponse| {
                let presented = request
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default();
                // Loopback is not authentication: every other process on the
                // machine can reach this port.
                if bearer_matches(&token, presented) {
                    Ok(response)
                } else {
                    let mut refusal =
                        ErrorResponse::new(Some("missing or wrong bearer token".into()));
                    *refusal.status_mut() = StatusCode::UNAUTHORIZED;
                    Err(refusal)
                }
            },
            Some(wire_config()),
        )
        .await
        .context("websocket upgrade")?;
        Ok(socket)
    }

    /// Handle one client frame, returning everything it should answer with.
    async fn dispatch(&self, text: &str) -> Dispatched {
        let message: ClientMessage = match serde_json::from_str(text) {
            Ok(message) => message,
            Err(error) => {
                // The id is recovered from the raw frame so the client that
                // sent it gets an answer. This is the case of a client newer
                // than its daemon — a method this build has never heard of —
                // and answering id 0 would leave that client waiting forever
                // for a reply that had already been sent.
                return Dispatched::just(ServerMessage::Error {
                    id: recover_request_id(text),
                    error: RpcError::malformed(error.to_string()),
                });
            }
        };

        match message {
            // The version is checked before the token, so a client on the
            // wrong contract is told that rather than sent chasing a token
            // problem it does not have.
            ClientMessage::Hello { .. } => Dispatched::just(ginka_core::daemon::greet(
                &self.token,
                self.epoch,
                self.hub.current_seq(),
                &self.version,
                &message,
            )),
            ClientMessage::Request { id, payload } => {
                let stop = matches!(*payload, Request::Shutdown);
                let answer = match self.handle(*payload).await {
                    Ok(response) => ServerMessage::Response {
                        id,
                        payload: Box::new(response),
                    },
                    Err(error) => ServerMessage::Error { id, error },
                };
                Dispatched {
                    messages: vec![answer],
                    stop,
                }
            }
            ClientMessage::Resume { after } => Dispatched {
                messages: match self.hub.replay_after(after) {
                    Ok(entries) => entries
                        .into_iter()
                        .map(|entry| ServerMessage::Event {
                            seq: entry.seq,
                            payload: entry.event,
                        })
                        .collect(),
                    Err(gap) => vec![ServerMessage::Gap { oldest: gap.oldest }],
                },
                stop: false,
            },
        }
    }

    /// Run one request on the blocking pool.
    ///
    /// `Service` shells out to git and talks to SQLite, so it must not run on
    /// an executor thread that other connections' pushes are waiting on.
    async fn handle(&self, request: Request) -> Result<ginka_protocol::rpc::Response, RpcError> {
        let service = self.service.clone();
        // Locked only while state is touched: a push or a `gh` call waits
        // on the network with the service free for everyone else.
        smol::unblock(move || contained(|| ginka_core::service::handle_shared(&service, request)))
            .await
    }
}

/// Run one request's handling so that a panic in it becomes that request's
/// error instead of the connection's end.
///
/// A bug in one request must not cost the client its connection — and with
/// it every push it is waiting on — or leave it waiting forever for an
/// answer that will never come. The service's lock recovers from the poison
/// a panic leaves (see [`ginka_core::service::handle_shared`]).
fn contained(
    handle: impl FnOnce() -> Result<ginka_protocol::rpc::Response, RpcError>,
) -> Result<ginka_protocol::rpc::Response, RpcError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(handle)).unwrap_or_else(|panic| {
        let why = panic
            .downcast_ref::<&str>()
            .map(|why| why.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_string());
        tracing::error!(%why, "a request panicked");
        Err(RpcError::failed(format!(
            "the daemon hit an internal error handling this request: {why}"
        )))
    })
}

/// Apply the protocol's message bound to everything received from a client.
///
/// One attachment can occupy one frame, so the frame and assembled-message
/// bounds intentionally match instead of inheriting tungstenite's smaller
/// default frame limit.
fn wire_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES))
        .max_frame_size(Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_daemons_bearer_token_opens_a_connection() {
        assert!(bearer_matches("s3cret", "Bearer s3cret"));
        assert!(!bearer_matches("s3cret", "Bearer s3cres"));
        assert!(
            !bearer_matches("s3cret", "s3cret"),
            "the scheme is required"
        );
        assert!(!bearer_matches("s3cret", "Basic s3cret"));
        assert!(!bearer_matches("s3cret", ""));
        assert!(
            !bearer_matches("", "Bearer "),
            "an empty token never matches"
        );
    }

    #[test]
    fn a_request_that_panics_is_answered_with_an_error() {
        let answered = contained(|| panic!("a bug in one request"));
        let error = answered.expect_err("a panic is that request's error");
        assert_eq!(error.code, "failed");
        assert!(
            error.message.contains("a bug in one request"),
            "{}",
            error.message
        );

        let fine = contained(|| Ok(ginka_protocol::rpc::Response::Ack));
        assert!(matches!(fine, Ok(ginka_protocol::rpc::Response::Ack)));
    }

    #[test]
    fn the_daemon_bounds_client_messages_and_their_frames() {
        let config = wire_config();

        assert_eq!(
            config.max_message_size,
            Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES)
        );
        assert_eq!(
            config.max_frame_size,
            Some(ginka_protocol::MAX_WIRE_MESSAGE_BYTES)
        );
    }

    #[test]
    fn a_frame_that_will_not_parse_is_still_answered_to_its_sender() {
        // A client newer than its daemon sends a method this build has never
        // heard of. Answering id 0 leaves that client waiting for a reply it
        // has already been sent -- which is what a `ginka` that outran its
        // running daemon looks like: a command that hangs.
        assert_eq!(
            recover_request_id(
                r#"{"type":"request","id":7,"payload":{"method":"from_the_future"}}"#
            ),
            7
        );
    }

    #[test]
    fn a_frame_with_no_id_at_all_is_answered_to_nobody() {
        assert_eq!(recover_request_id("not json"), 0);
        assert_eq!(recover_request_id(r#"{"type":"resume"}"#), 0);
        assert_eq!(recover_request_id(r#"{"id":"not a number"}"#), 0);
    }
}
