use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message, Utf8Bytes};
use tokio_tungstenite::{WebSocketStream, client_async};

use super::constants::{
    CLIENT_DROPPED, CONTROL_PATH, HANDSHAKE_TIMEOUT, MAX_BOOTSTRAP_BYTES, MAX_REPLAY_EVENTS, SUBPROTOCOL,
};
use super::{
    Reconnect, ReconnectSignal, RexClient, RexClientError, RexConnection, RexEndpoint, RexEvent, RexEventStream,
    RexReply, RexRequest,
};

#[derive(Clone)]
pub struct RexControlClient {
    pub endpoint: RexEndpoint,
    pub request_timeout: Duration,
    shared: Arc<Shared>,
    shutdown: Arc<Shutdown>,
}

impl fmt::Debug for RexControlClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RexControlClient")
            .field("endpoint", &self.endpoint)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl RexControlClient {
    pub fn new(endpoint: RexEndpoint) -> Self {
        let (events, _) = broadcast::channel(1024);
        let (reconnects, _) = broadcast::channel(64);
        Self {
            endpoint,
            request_timeout: Duration::from_secs(30),
            shared: Arc::new(Shared {
                state: Mutex::new(None),
                reconnect_token: Mutex::new(None),
                replay: Mutex::new(Vec::new()),
                events,
                reconnects,
                generation: AtomicU64::new(1),
                next_request_id: AtomicU64::new(1),
                bootstrap_seq: AtomicU64::new(0),
                started: AtomicBool::new(false),
                connect_lock: tokio::sync::Mutex::new(()),
            }),
            shutdown: Arc::new(Shutdown {
                dropped: AtomicBool::new(false),
                notify: Arc::new(tokio::sync::Notify::new()),
            }),
        }
    }

    pub fn with_request_timeout(mut self, request_timeout: Duration) -> Self {
        self.request_timeout = request_timeout;
        self
    }

    pub fn bootstrap_seq(&self) -> u64 {
        self.shared.bootstrap_seq.load(Ordering::Acquire)
    }

    pub fn connection(&self) -> Option<RexConnection> {
        lock(&self.shared.state)
            .as_ref()
            .map(|active| active.connection.clone())
    }
}

#[derive(Debug)]
struct Shutdown {
    dropped: AtomicBool,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

#[derive(Debug)]
struct Shared {
    state: Mutex<Option<ActiveConnection>>,
    reconnect_token: Mutex<Option<String>>,
    replay: Mutex<Vec<Result<RexEvent, RexClientError>>>,
    events: broadcast::Sender<Result<RexEvent, RexClientError>>,
    reconnects: broadcast::Sender<Reconnect>,
    generation: AtomicU64,
    next_request_id: AtomicU64,
    bootstrap_seq: AtomicU64,
    started: AtomicBool,
    connect_lock: tokio::sync::Mutex<()>,
}

#[derive(Clone, Debug)]
struct ActiveConnection {
    generation: u64,
    command_tx: mpsc::Sender<Command>,
    connection: RexConnection,
}

type ReplySender = oneshot::Sender<Result<RexReply, RexClientError>>;

/// The calls sent on one control connection that still wait for a response.
#[derive(Debug, Default)]
pub(super) struct PendingCalls {
    calls: HashMap<String, ReplySender>,
}

impl PendingCalls {
    /// Tracks a new call and forgets calls whose caller stopped waiting,
    /// such as a call that timed out before Rex answered.
    pub(super) fn insert(&mut self, id: String, reply: ReplySender) {
        self.calls.retain(|_, waiting| !waiting.is_closed());
        self.calls.insert(id, reply);
    }

    pub(super) fn take(&mut self, id: &str) -> Option<ReplySender> {
        self.calls.remove(id)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.calls.len()
    }

    /// Fails every call still waiting when the connection ends.
    fn fail_all(self, reason: &str) {
        for (_, reply) in self.calls {
            let _ = reply.send(Err(RexClientError::Connect(reason.to_owned())));
        }
    }
}

#[derive(Debug)]
enum Command {
    Call {
        id: String,
        text: String,
        deadline: Instant,
        reply: oneshot::Sender<Result<RexReply, RexClientError>>,
    },
}

#[derive(Debug)]
struct OpenedSession {
    socket: WebSocketStream<UnixStream>,
    connection: RexConnection,
    bootstrap_seq: u64,
    initial_events: Vec<RexEvent>,
    reconnect_token: String,
}

#[derive(Debug)]
struct Session {
    socket: WebSocketStream<UnixStream>,
    bootstrap_seq: u64,
    command_rx: mpsc::Receiver<Command>,
    initial_events: Vec<RexEvent>,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "hello")]
struct Hello {
    api_revision: u32,
    api_min_revision: u32,
    client: HelloClient,
    #[serde(skip_serializing_if = "Option::is_none")]
    reconnect_token: Option<String>,
}

#[derive(Serialize)]
struct HelloClient {
    kind: &'static str,
    platform: &'static str,
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "request")]
struct WireRequest<'a, T> {
    id: &'a str,
    method: &'a str,
    payload: T,
}

#[derive(Serialize)]
struct Bootstrap {
    event_scope: &'static str,
}

#[derive(Debug, Deserialize)]
struct Welcome {
    protocol: String,
    limits: WelcomeLimits,
    client: WelcomeClient,
    api_revision: u32,
    /// Live Rex 1.0.1 omits this field; older drafts of the protocol sent it.
    #[serde(default)]
    api_min_revision: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct WelcomeLimits {
    max_message_bytes: usize,
}

#[derive(Debug, Deserialize)]
struct WelcomeClient {
    reconnect_token: String,
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    id: String,
    seq: Option<u64>,
    #[serde(default)]
    payload: Value,
    error: Option<WireError>,
}

impl WireResponse {
    fn into_reply(self) -> Result<RexReply, RexClientError> {
        if let Some(error) = self.error {
            return Err(RexClientError::Rex {
                code: error.code,
                status: error.status,
            });
        }
        let seq = self
            .seq
            .ok_or_else(|| RexClientError::Protocol("Rex success response is missing seq".to_owned()))?;
        Ok(RexReply {
            seq,
            payload: self.payload,
        })
    }
}

#[derive(Debug, Deserialize)]
struct WireError {
    code: String,
    #[serde(default)]
    status: u16,
}

#[derive(Debug, Deserialize)]
struct WireEvent {
    seq: u64,
    payload: Value,
}

#[derive(Debug)]
enum Inbound {
    Response(WireResponse),
    Event(WireEvent),
}

#[async_trait]
impl RexClient for RexControlClient {
    async fn connect(&self) -> Result<RexConnection, RexClientError> {
        let _guard = self.shared.connect_lock.lock().await;
        if let Some(active) = lock(&self.shared.state).as_ref() {
            return Ok(active.connection.clone());
        }
        if self.shared.started.load(Ordering::Acquire) {
            return Err(RexClientError::NotConnected);
        }

        let reconnect_token = lock(&self.shared.reconnect_token).clone();
        let opened = open_session(
            &self.endpoint,
            reconnect_token,
            self.request_timeout,
            &self.shared.next_request_id,
        )
        .await?;
        let connection = opened.connection.clone();
        let (command_tx, command_rx) = mpsc::channel(64);

        self.shared.started.store(true, Ordering::Release);
        *lock(&self.shared.reconnect_token) = Some(opened.reconnect_token.clone());
        self.shared.bootstrap_seq.store(opened.bootstrap_seq, Ordering::Release);
        lock(&self.shared.replay).clear();
        *lock(&self.shared.state) = Some(ActiveConnection {
            generation: 1,
            command_tx,
            connection: connection.clone(),
        });

        let shared = Arc::clone(&self.shared);
        let shutdown = Arc::downgrade(&self.shutdown);
        let endpoint = self.endpoint.clone();
        let request_timeout = self.request_timeout;
        tokio::spawn(async move {
            let session = Session {
                socket: opened.socket,
                bootstrap_seq: opened.bootstrap_seq,
                command_rx,
                initial_events: opened.initial_events,
            };
            supervise(shared, shutdown, endpoint, request_timeout, session).await;
        });

        Ok(connection)
    }

    async fn call(&self, request: RexRequest) -> Result<RexReply, RexClientError> {
        let id = format!(
            "rex-nats-{}",
            self.shared.next_request_id.fetch_add(1, Ordering::Relaxed)
        );
        let (command_tx, max_message_bytes) = {
            let state = lock(&self.shared.state);
            let active = state.as_ref().ok_or(RexClientError::NotConnected)?;
            (active.command_tx.clone(), active.connection.max_message_bytes)
        };
        let text = serde_json::to_string(&WireRequest {
            id: &id,
            method: request.method.as_str(),
            payload: &request.payload,
        })
        .map_err(|error| RexClientError::Protocol(format!("failed to encode Rex request: {error}")))?;
        if text.len() > max_message_bytes {
            return Err(RexClientError::MessageTooLarge {
                size: text.len(),
                max: max_message_bytes,
            });
        }

        let (reply_tx, reply_rx) = oneshot::channel();
        let deadline = Instant::now() + self.request_timeout;
        let command = Command::Call {
            id,
            text,
            deadline,
            reply: reply_tx,
        };
        before(deadline, command_tx.send(command))
            .await?
            .map_err(|_| RexClientError::NotConnected)?;
        before(deadline, reply_rx)
            .await?
            .map_err(|_| RexClientError::NotConnected)?
    }

    async fn subscribe_events(&self) -> Result<RexEventStream, RexClientError> {
        let (replay, receiver) = {
            let mut replay = lock(&self.shared.replay);
            let receiver = self.shared.events.subscribe();
            (std::mem::take(&mut *replay), receiver)
        };
        let live = stream::unfold(receiver, |mut receiver| async move {
            match receiver.recv().await {
                Ok(item) => Some((item, receiver)),
                Err(broadcast::error::RecvError::Lagged(_)) => Some((Err(RexClientError::EventStreamEnded), receiver)),
                Err(broadcast::error::RecvError::Closed) => None,
            }
        });
        Ok(Box::pin(stream::iter(replay).chain(live)))
    }

    fn reconnect_signal(&self) -> ReconnectSignal {
        let receiver = self.shared.reconnects.subscribe();
        Box::pin(stream::unfold(receiver, |mut receiver| async move {
            loop {
                match receiver.recv().await {
                    Ok(item) => return Some((item, receiver)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        }))
    }

    fn connection(&self) -> Option<RexConnection> {
        RexControlClient::connection(self)
    }

    fn connection_generation(&self) -> Option<u64> {
        lock(&self.shared.state).as_ref().map(|active| active.generation)
    }
}

async fn open_session(
    endpoint: &RexEndpoint,
    reconnect_token: Option<String>,
    request_timeout: Duration,
    next_request_id: &AtomicU64,
) -> Result<OpenedSession, RexClientError> {
    let handshake = Instant::now() + HANDSHAKE_TIMEOUT;
    let stream = before(handshake, UnixStream::connect(&endpoint.socket_path))
        .await?
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut => RexClientError::Connect(format!("failed to connect to Rex: {error}")),
            kind => RexClientError::Endpoint(kind),
        })?;

    let uri = format!("ws://localhost{CONTROL_PATH}");
    let mut request = uri
        .into_client_request()
        .map_err(|error| RexClientError::Protocol(format!("failed to build Rex upgrade: {error}")))?;
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(SUBPROTOCOL));
    let (mut socket, response) = before(handshake, client_async(request, stream))
        .await?
        .map_err(socket_error)?;
    let selected_protocol = response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|value| value.to_str().ok());
    if selected_protocol != Some(SUBPROTOCOL) {
        return Err(RexClientError::Protocol(
            "Rex did not negotiate rex.control.v1".to_owned(),
        ));
    }

    let hello = Hello {
        api_revision: endpoint.api_revision,
        api_min_revision: endpoint.api_min_revision,
        client: HelloClient {
            kind: "agent",
            platform: "other",
            name: "rex-nats-adapter",
            version: env!("CARGO_PKG_VERSION"),
        },
        reconnect_token,
    };
    let hello_text = serde_json::to_string(&hello)
        .map_err(|error| RexClientError::Protocol(format!("failed to encode Rex hello: {error}")))?;
    if hello_text.len() >= 512 {
        return Err(RexClientError::Protocol("Rex hello exceeds 512 bytes".to_owned()));
    }
    before(handshake, socket.send(Message::Text(hello_text.into())))
        .await?
        .map_err(socket_error)?;

    let text = read_text(&mut socket, handshake).await?;
    let welcome_value: Value = serde_json::from_str(text.as_str())
        .map_err(|error| RexClientError::Protocol(format!("invalid Rex JSON: {error}")))?;
    if welcome_value.get("type").and_then(Value::as_str) != Some("welcome") {
        return Err(RexClientError::Protocol("Rex did not send welcome first".to_owned()));
    }
    let welcome: Welcome = serde_json::from_value(welcome_value)
        .map_err(|error| RexClientError::Protocol(format!("invalid Rex welcome: {error}")))?;
    if welcome.protocol != SUBPROTOCOL {
        return Err(RexClientError::Protocol(
            "Rex welcome selected an unsupported protocol".to_owned(),
        ));
    }
    let server_min_revision = welcome.api_min_revision.unwrap_or(welcome.api_revision);
    if welcome.api_revision < endpoint.api_min_revision
        || welcome.api_revision > endpoint.api_revision
        || server_min_revision > endpoint.api_revision
    {
        return Err(RexClientError::Protocol("Rex API revision is incompatible".to_owned()));
    }
    if welcome.limits.max_message_bytes == 0 {
        return Err(RexClientError::Protocol(
            "Rex advertised a zero message limit".to_owned(),
        ));
    }

    let bootstrap_id = format!("rex-nats-bootstrap-{}", next_request_id.fetch_add(1, Ordering::Relaxed));
    let bootstrap = WireRequest {
        id: &bootstrap_id,
        method: "session.bootstrap",
        payload: Bootstrap { event_scope: "all" },
    };
    let bootstrap_text = serde_json::to_string(&bootstrap)
        .map_err(|error| RexClientError::Protocol(format!("failed to encode Rex bootstrap: {error}")))?;
    if bootstrap_text.len() > welcome.limits.max_message_bytes {
        return Err(RexClientError::MessageTooLarge {
            size: bootstrap_text.len(),
            max: welcome.limits.max_message_bytes,
        });
    }
    let deadline = Instant::now() + request_timeout;
    before(deadline, socket.send(Message::Text(bootstrap_text.into())))
        .await?
        .map_err(socket_error)?;

    let mut initial_events = Vec::new();
    let mut buffered_bytes = 0_usize;
    let response = loop {
        let text = read_text(&mut socket, deadline).await?;
        match parse_inbound(text.as_str())? {
            Some(Inbound::Event(event)) => {
                buffered_bytes = buffered_bytes.saturating_add(text.len());
                if initial_events.len() >= MAX_REPLAY_EVENTS || buffered_bytes > MAX_BOOTSTRAP_BYTES {
                    return Err(RexClientError::Connect(
                        "Rex bootstrap event buffer exceeded".to_owned(),
                    ));
                }
                initial_events.push(RexEvent {
                    seq: event.seq,
                    payload: event.payload,
                });
            }
            Some(Inbound::Response(response)) if response.id == bootstrap_id => break response,
            _ => {}
        }
    };
    let response = response.into_reply()?;

    initial_events.retain(|event| event.seq > response.seq);
    initial_events.sort_by_key(|event| event.seq);
    initial_events.dedup_by_key(|event| event.seq);
    let mut previous = response.seq;
    for event in &initial_events {
        if event.seq != previous + 1 {
            return Err(RexClientError::EventSequence {
                expected: previous + 1,
                actual: event.seq,
            });
        }
        previous = event.seq;
    }
    let server_status = response.payload.get("server_status").unwrap_or(&Value::Null);
    let connection = RexConnection {
        host_id: server_status
            .get("host_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        rex_instance_id: server_status
            .get("instance_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        api_revision: welcome.api_revision,
        max_message_bytes: welcome.limits.max_message_bytes,
    };

    Ok(OpenedSession {
        socket,
        connection,
        bootstrap_seq: response.seq,
        initial_events,
        reconnect_token: welcome.client.reconnect_token,
    })
}

async fn supervise(
    shared: Arc<Shared>,
    shutdown: Weak<Shutdown>,
    endpoint: RexEndpoint,
    request_timeout: Duration,
    mut session: Session,
) {
    let mut last_event_seq = session.bootstrap_seq;
    for event in session.initial_events.drain(..) {
        last_event_seq = event.seq;
        publish_event(&shared, event);
    }

    loop {
        let reason = run_session(
            &shared,
            session.socket,
            session.command_rx,
            last_event_seq,
            request_timeout,
            &shutdown,
        )
        .await;
        let generation = shared.generation.load(Ordering::Acquire);
        let was_current = {
            let mut state = lock(&shared.state);
            if state.as_ref().is_some_and(|active| active.generation == generation) {
                state.take();
                true
            } else {
                false
            }
        };
        if !was_current || reason == CLIENT_DROPPED {
            return;
        }

        let _ = shared.events.send(Err(RexClientError::Connect(reason.clone())));

        let mut backoff = Duration::from_millis(25);
        let opened = loop {
            tokio::select! {
                () = sleep(backoff) => {}
                () = shutdown_signal(&shutdown) => return,
            }
            let token = lock(&shared.reconnect_token).clone();
            let attempt = open_session(&endpoint, token, request_timeout, &shared.next_request_id);
            let opened = tokio::select! {
                opened = attempt => opened,
                () = shutdown_signal(&shutdown) => return,
            };
            match opened {
                Ok(opened) => break opened,
                Err(error) => {
                    if matches!(error, RexClientError::EventSequence { .. }) {
                        let _ = shared.events.send(Err(error));
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(2));
                }
            }
        };

        let generation = shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let (command_tx, new_command_rx) = mpsc::channel(64);
        *lock(&shared.reconnect_token) = Some(opened.reconnect_token.clone());
        shared.bootstrap_seq.store(opened.bootstrap_seq, Ordering::Release);
        lock(&shared.replay).clear();
        *lock(&shared.state) = Some(ActiveConnection {
            generation,
            command_tx,
            connection: opened.connection.clone(),
        });
        let _ = shared.reconnects.send(Reconnect {
            generation,
            reason: reason.clone(),
        });
        last_event_seq = opened.bootstrap_seq;
        for event in opened.initial_events {
            last_event_seq = event.seq;
            publish_event(&shared, event);
        }

        session.socket = opened.socket;
        session.command_rx = new_command_rx;
    }
}

async fn run_session(
    shared: &Arc<Shared>,
    mut socket: WebSocketStream<UnixStream>,
    mut command_rx: mpsc::Receiver<Command>,
    bootstrap_seq: u64,
    request_timeout: Duration,
    shutdown: &Weak<Shutdown>,
) -> String {
    let mut pending = PendingCalls::default();
    let mut last_event_seq = bootstrap_seq;
    let reason = loop {
        tokio::select! {
            command = command_rx.recv() => {
                match command {
                    Some(Command::Call { id, text, deadline, reply }) => {
                        if reply.is_closed() {
                            continue;
                        }
                        if Instant::now() >= deadline {
                            let _ = reply.send(Err(RexClientError::Timeout));
                            continue;
                        }
                        pending.insert(id, reply);
                        let write = socket.send(Message::Text(text.into()));
                        if let Err(reason) = write_control(write, deadline, shutdown).await {
                            break reason;
                        }
                    }
                    None => break CLIENT_DROPPED.to_owned(),
                }
            }
            frame = socket.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        match parse_inbound(text.as_str()) {
                            Ok(Some(Inbound::Response(response))) => {
                                if let Some(reply) = pending.take(&response.id) {
                                    let _ = reply.send(response.into_reply());
                                }
                            }
                            Ok(Some(Inbound::Event(event))) => {
                                if event.seq <= last_event_seq {
                                    continue;
                                }
                                if event.seq != last_event_seq + 1 {
                                    let expected = last_event_seq + 1;
                                    let _ = shared.events.send(Err(RexClientError::EventSequence {
                                        expected,
                                        actual: event.seq,
                                    }));
                                    break format!(
                                        "Rex event sequence discontinuity: expected {expected}, received {}",
                                        event.seq
                                    );
                                }
                                last_event_seq = event.seq;
                                publish_event(shared, RexEvent {
                                    seq: event.seq,
                                    payload: event.payload,
                                });
                            }
                            Ok(None) => {}
                            Err(error) => break error.to_string(),
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        let deadline = Instant::now() + request_timeout;
                        if let Err(reason) = write_control(socket.flush(), deadline, shutdown).await {
                            break reason;
                        }
                    }
                    Some(Ok(Message::Close(_))) => break "Rex control connection closed".to_owned(),
                    Some(Ok(Message::Binary(_))) => break "Rex sent a binary control message".to_owned(),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => break format!("Rex control connection failed: {error}"),
                    None => break "Rex control connection ended".to_owned(),
                }
            }
            () = shutdown_signal(shutdown) => break CLIENT_DROPPED.to_owned(),
        }
    };

    pending.fail_all(&reason);
    reason
}

fn parse_inbound(text: &str) -> Result<Option<Inbound>, RexClientError> {
    let value: Value =
        serde_json::from_str(text).map_err(|error| RexClientError::Protocol(format!("invalid Rex JSON: {error}")))?;
    match value.get("type").and_then(Value::as_str) {
        Some("response") => serde_json::from_value(value)
            .map(Inbound::Response)
            .map(Some)
            .map_err(|error| RexClientError::Protocol(format!("invalid Rex response: {error}"))),
        Some("event") => serde_json::from_value(value)
            .map(Inbound::Event)
            .map(Some)
            .map_err(|error| RexClientError::Protocol(format!("invalid Rex event: {error}"))),
        _ => Ok(None),
    }
}

// An always-ready stream can win a timeout poll even after the deadline.
async fn before<T>(deadline: Instant, future: impl Future<Output = T>) -> Result<T, RexClientError> {
    if Instant::now() >= deadline {
        return Err(RexClientError::Timeout);
    }
    timeout_at(deadline, future).await.map_err(|_| RexClientError::Timeout)
}

fn socket_error(error: SocketError) -> RexClientError {
    match error {
        SocketError::ConnectionClosed
        | SocketError::AlreadyClosed
        | SocketError::Io(_)
        | SocketError::Protocol(ProtocolError::HandshakeIncomplete | ProtocolError::ResetWithoutClosingHandshake) => {
            RexClientError::Connect(error.to_string())
        }
        SocketError::Http(ref response) if response.status().is_server_error() => {
            RexClientError::Connect(error.to_string())
        }
        _ => RexClientError::Protocol(error.to_string()),
    }
}

async fn read_text(socket: &mut WebSocketStream<UnixStream>, deadline: Instant) -> Result<Utf8Bytes, RexClientError> {
    loop {
        match before(deadline, socket.next()).await? {
            Some(Ok(Message::Text(text))) => return Ok(text),
            Some(Ok(Message::Ping(_))) => before(deadline, socket.flush()).await?.map_err(socket_error)?,
            Some(Ok(Message::Close(_))) | None => {
                return Err(RexClientError::Connect("Rex closed the control connection".to_owned()));
            }
            Some(Ok(Message::Binary(_))) => {
                return Err(RexClientError::Protocol("Rex sent a binary control message".to_owned()));
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => return Err(socket_error(error)),
        }
    }
}

async fn write_control(
    write: impl Future<Output = Result<(), SocketError>>,
    deadline: Instant,
    shutdown: &Weak<Shutdown>,
) -> Result<(), String> {
    tokio::select! {
        biased;
        () = shutdown_signal(shutdown) => Err(CLIENT_DROPPED.to_owned()),
        result = before(deadline, write) => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(format!("Rex control write failed: {error}")),
            Err(_) => Err("Rex control write timed out".to_owned()),
        }
    }
}

fn publish_event(shared: &Arc<Shared>, event: RexEvent) {
    let item = Ok(event);
    let mut replay = lock(&shared.replay);
    replay.push(item.clone());
    if replay.len() > MAX_REPLAY_EVENTS {
        let _ = replay.remove(0);
    }
    let _ = shared.events.send(item);
}

async fn shutdown_signal(shutdown: &Weak<Shutdown>) {
    loop {
        let notify = {
            let Some(shutdown) = shutdown.upgrade() else {
                return;
            };
            if shutdown.dropped.load(Ordering::Acquire) {
                return;
            }
            Arc::clone(&shutdown.notify)
        };
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if shutdown.upgrade().is_none() {
            return;
        }
        notified.await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dropping_the_last_client_interrupts_a_pending_control_write() {
        let client = RexControlClient::new(RexEndpoint {
            socket_path: "unused.sock".into(),
            api_revision: 31,
            api_min_revision: 31,
        });
        let shutdown = Arc::downgrade(&client.shutdown);
        let (started, pending) = oneshot::channel();
        let blocked = async {
            started.send(()).expect("signal pending write");
            std::future::pending::<Result<(), SocketError>>().await
        };
        let task =
            tokio::spawn(
                async move { write_control(blocked, Instant::now() + Duration::from_secs(30), &shutdown).await },
            );
        pending.await.expect("the write was polled");
        drop(client);
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("write did not stop")
            .expect("writer task");
        assert_eq!(result, Err(CLIENT_DROPPED.to_owned()));
    }
}
