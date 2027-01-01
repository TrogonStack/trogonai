#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::Message;
use futures_util::{SinkExt, StreamExt};
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::{self, ReplyError, ServiceError as ReplyServiceError};
use rex_nats::event_sink::expected_stream_config;
use rex_nats::subjects::{AdapterMethod, HostAlias};
use rex_nats::{Adapter, Settings};
use serde_json::{Value, json};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::http::HeaderValue;
use trogon_nats::test_support::TlsTestServer;
use trogon_nats::{
    CredentialValue, DottedNatsToken, Location, NatsAuth, NatsConfig, NatsTls, connect_with_inbox_prefix,
};
use trogonai_base_proto::google::rpc::ErrorInfo;
use trogonai_rex_proto::v1::{
    EventEnvelope, GetHostStatusRequest, GetHostStatusResponse, GetStateSnapshotRequest, GetStateSnapshotResponse,
    ListSessionsRequest, ListSessionsResponse, OpenSessionRequest, OpenSessionResponse, ScreenInvalidated,
};

const BOUND: Duration = Duration::from_secs(15);
const REQUEST_BOUND: Duration = Duration::from_secs(2);
const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const EVENT_SESSION_ID: &str = "session:9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const EVENT_SESSION_KEY: &str = "9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const REBUILD_SESSION_ID: &str = "session:7f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const REBUILD_SESSION_KEY: &str = "7f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OPENED_SESSION_ID: &str = "session:6f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OPENED_WINDOW_ID: &str = "window:6173db30-c5f2-4c89-b344-d9a4fd7db621";
const OPENED_BLOCK_ID: &str = "block:118f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3";

struct TestGate {
    open: Mutex<bool>,
    notify: Notify,
}

impl TestGate {
    fn open() -> Self {
        Self {
            open: Mutex::new(true),
            notify: Notify::new(),
        }
    }

    fn close(&self) {
        *self.open.lock().expect("gate") = false;
    }

    fn release(&self) {
        *self.open.lock().expect("gate") = true;
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            if *self.open.lock().expect("gate") {
                return;
            }
            notified.await;
        }
    }
}

struct FakeRex {
    _directory: tempfile::TempDir,
    socket_path: PathBuf,
    events: broadcast::Sender<Value>,
    close: broadcast::Sender<()>,
    requests: Arc<Mutex<Vec<Value>>>,
    connections: Arc<AtomicUsize>,
    connected: Arc<Notify>,
    pause_next_snapshot: Arc<AtomicBool>,
    snapshot_reading: Arc<AtomicBool>,
    snapshot_started: Arc<Notify>,
    snapshot_gate: Arc<TestGate>,
    task: JoinHandle<()>,
}

impl FakeRex {
    fn start() -> Self {
        let directory = tempfile::tempdir().expect("tempdir");
        let socket_path = directory.path().join("rex.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind fake Rex socket");
        let (events, _) = broadcast::channel(64);
        let (close, _) = broadcast::channel(4);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let connected = Arc::new(Notify::new());
        let pause_next_snapshot = Arc::new(AtomicBool::new(false));
        let snapshot_reading = Arc::new(AtomicBool::new(false));
        let snapshot_started = Arc::new(Notify::new());
        let snapshot_gate = Arc::new(TestGate::open());
        let task = tokio::spawn(accept_connections(
            listener,
            events.clone(),
            close.clone(),
            requests.clone(),
            connections.clone(),
            connected.clone(),
            pause_next_snapshot.clone(),
            snapshot_reading.clone(),
            snapshot_started.clone(),
            snapshot_gate.clone(),
        ));
        Self {
            _directory: directory,
            socket_path,
            events,
            close,
            requests,
            connections,
            connected,
            pause_next_snapshot,
            snapshot_reading,
            snapshot_started,
            snapshot_gate,
            task,
        }
    }

    fn send_event(&self, seq: u64, payload: Value) {
        self.events
            .send(json!({"type": "event", "seq": seq, "payload": payload}))
            .expect("Rex event receiver");
    }

    fn close_connection(&self) {
        self.close.send(()).expect("Rex close receiver");
    }

    fn pause_next_snapshot(&self) {
        self.snapshot_gate.close();
        self.pause_next_snapshot.store(true, Ordering::SeqCst);
    }

    fn release_snapshot(&self) {
        self.snapshot_gate.release();
    }

    async fn wait_for_connections(&self, expected: usize) {
        timeout(BOUND, async {
            loop {
                let notified = self.connected.notified();
                if self.connections.load(Ordering::Acquire) >= expected {
                    return;
                }
                notified.await;
            }
        })
        .await
        .expect("Rex connection");
    }

    async fn wait_for_snapshot_read(&self) {
        timeout(BOUND, async {
            loop {
                let notified = self.snapshot_started.notified();
                if self.snapshot_reading.load(Ordering::Acquire) {
                    return;
                }
                notified.await;
            }
        })
        .await
        .expect("Rex snapshot read");
    }

    fn request(&self, method: &str) -> Option<Value> {
        self.requests
            .lock()
            .expect("requests")
            .iter()
            .find(|request| request["method"] == method)
            .cloned()
    }
}

impl Drop for FakeRex {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[allow(clippy::too_many_arguments)]
async fn accept_connections(
    listener: UnixListener,
    events: broadcast::Sender<Value>,
    close: broadcast::Sender<()>,
    requests: Arc<Mutex<Vec<Value>>>,
    connections: Arc<AtomicUsize>,
    connected: Arc<Notify>,
    pause_next_snapshot: Arc<AtomicBool>,
    snapshot_reading: Arc<AtomicBool>,
    snapshot_started: Arc<Notify>,
    snapshot_gate: Arc<TestGate>,
) {
    let mut connection_index = 0_u64;
    while let Ok((stream, _)) = listener.accept().await {
        connection_index += 1;
        let events = events.clone();
        let close = close.clone();
        let requests = requests.clone();
        let connections = connections.clone();
        let connected = connected.clone();
        let pause_next_snapshot = pause_next_snapshot.clone();
        let snapshot_reading = snapshot_reading.clone();
        let snapshot_started = snapshot_started.clone();
        let snapshot_gate = snapshot_gate.clone();
        tokio::spawn(async move {
            serve_connection(
                stream,
                connection_index,
                events,
                close,
                requests,
                connections,
                connected,
                pause_next_snapshot,
                snapshot_reading,
                snapshot_started,
                snapshot_gate,
            )
            .await;
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_connection(
    stream: UnixStream,
    connection_index: u64,
    events: broadcast::Sender<Value>,
    close: broadcast::Sender<()>,
    requests: Arc<Mutex<Vec<Value>>>,
    connections: Arc<AtomicUsize>,
    connected: Arc<Notify>,
    pause_next_snapshot: Arc<AtomicBool>,
    snapshot_reading: Arc<AtomicBool>,
    snapshot_started: Arc<Notify>,
    snapshot_gate: Arc<TestGate>,
) {
    let mut socket = accept_control(stream).await;
    let hello = read_json(&mut socket).await;
    assert_eq!(hello["type"], "hello");
    send_json(
        &mut socket,
        json!({
            "type": "welcome",
            "protocol": "rex.control.v1",
            "limits": {"max_message_bytes": 1_048_576},
            "client": {"id": "client:test", "reconnect_token": format!("token-{connection_index}"), "resumed": connection_index > 1},
            "api_revision": 31,
            "api_server_revision": 31
        }),
    )
    .await;
    let bootstrap = read_json(&mut socket).await;
    assert_eq!(bootstrap["method"], "session.bootstrap");
    let (snapshot_seq, host_id, instance_id, version, server_revision) = if connection_index == 1 {
        (0, "host-a", "instance-a", "1.0.1", 31)
    } else {
        (10, "host-b", "instance-b", "1.1.0", 32)
    };
    send_json(
        &mut socket,
        json!({
            "type": "response",
            "id": bootstrap["id"],
            "seq": snapshot_seq,
            "payload": {
                "client_id": "client:test",
                "server_status": {"host_id": host_id, "instance_id": instance_id},
                "attach_all": {"sessions": []},
                "selected_session": null
            }
        }),
    )
    .await;

    let (mut sink, mut stream) = socket.split();
    let (outgoing_tx, mut outgoing_rx) = mpsc::unbounded_channel::<Value>();
    let mut event_rx = events.subscribe();
    let mut close_rx = close.subscribe();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                outgoing = outgoing_rx.recv() => {
                    let Some(value) = outgoing else { break };
                    if sink.send(WsMessage::Text(value.to_string().into())).await.is_err() {
                        break;
                    }
                }
                event = event_rx.recv() => {
                    match event {
                        Ok(value) => {
                            if sink.send(WsMessage::Text(value.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = close_rx.recv() => {
                    let _ = sink.send(WsMessage::Close(None)).await;
                    break;
                }
            }
        }
    });

    connections.fetch_add(1, Ordering::Release);
    connected.notify_waiters();

    let mut response_seq = snapshot_seq;
    while let Some(frame) = stream.next().await {
        let Ok(WsMessage::Text(text)) = frame else {
            break;
        };
        let request: Value = serde_json::from_str(text.as_str()).expect("Rex request JSON");
        requests.lock().expect("requests").push(request.clone());
        let method = request["method"].as_str().unwrap_or_default();
        let this_response_seq = response_seq;
        if method == "session.list" && connection_index > 1 && pause_next_snapshot.swap(false, Ordering::SeqCst) {
            snapshot_reading.store(true, Ordering::Release);
            snapshot_started.notify_waiters();
            snapshot_gate.wait().await;
            snapshot_reading.store(false, Ordering::Release);
            response_seq = 11;
        }
        let payload = match method {
            "server.version" => json!({
                "rex_version": version,
                "version": version,
                "api_revision": server_revision
            }),
            "session.list" => json!({
                "sessions": [{"session_id": SESSION_ID, "label": "work"}]
            }),
            "session.view" => json!({
                "session_id": SESSION_ID,
                "label": "work",
                "revision": 1,
                "active_window_id": null,
                "windows": []
            }),
            "session.list_blocks" => json!({"blocks": []}),
            "session.create" => json!({
                "session_id": OPENED_SESSION_ID,
                "initial_windows": [{
                    "window_id": OPENED_WINDOW_ID,
                    "block_ids": [OPENED_BLOCK_ID],
                    "revision": 2
                }]
            }),
            _ => json!({}),
        };
        let response = json!({
            "type": "response",
            "id": request["id"],
            "seq": this_response_seq,
            "payload": payload
        });
        if outgoing_tx.send(response).is_err() {
            break;
        }
    }
    writer.abort();
}

#[allow(clippy::result_large_err)]
async fn accept_control(stream: UnixStream) -> WebSocketStream<UnixStream> {
    tokio_tungstenite::accept_hdr_async(stream, |request: &Request, mut response: Response| {
        assert_eq!(request.uri().path(), "/api/control");
        assert_eq!(
            request.headers().get("sec-websocket-protocol"),
            Some(&HeaderValue::from_static("rex.control.v1"))
        );
        response
            .headers_mut()
            .insert("sec-websocket-protocol", HeaderValue::from_static("rex.control.v1"));
        Ok(response)
    })
    .await
    .expect("WebSocket handshake")
}

async fn read_json(socket: &mut WebSocketStream<UnixStream>) -> Value {
    loop {
        match timeout(BOUND, socket.next())
            .await
            .expect("Rex frame timeout")
            .expect("Rex socket ended")
            .expect("Rex frame")
        {
            WsMessage::Text(text) => return serde_json::from_str(text.as_str()).expect("Rex JSON"),
            WsMessage::Ping(_) | WsMessage::Pong(_) => {}
            other => panic!("unexpected Rex frame: {other:?}"),
        }
    }
}

async fn send_json(socket: &mut WebSocketStream<UnixStream>, value: Value) {
    socket
        .send(WsMessage::Text(value.to_string().into()))
        .await
        .expect("send Rex frame");
}

struct Broker {
    _server: TlsTestServer,
    config: NatsConfig,
}

impl Broker {
    async fn start() -> Self {
        let token = uuid::Uuid::now_v7().simple().to_string();
        let server = TlsTestServer::start_with_configuration(&format!(
            "jetstream {{store_dir: \"/data\"}}\nauthorization {{token: \"{token}\"}}"
        ))
        .await;
        Self::new(server, &token)
    }

    fn new(server: TlsTestServer, token: &str) -> Self {
        let auth = NatsAuth::Token(CredentialValue::parse(token).expect("fixture credential"));
        let config = NatsConfig::new(vec![server.address().to_owned()], auth).with_tls(NatsTls::Enabled {
            ca: Some(Location::Path(server.ca())),
            client_cert: None,
        });
        Self {
            _server: server,
            config,
        }
    }

    async fn jetstream(&self) -> async_nats::jetstream::Context {
        async_nats::jetstream::new(trogon_nats::connect(&self.config, BOUND).await.expect("NATS client"))
    }
}

fn settings(server: &Broker, socket_path: PathBuf) -> Settings {
    Settings {
        host_alias: HostAlias::new("host-a").expect("host"),
        rex_socket: socket_path,
        nats: server.config.clone(),
        grants: Default::default(),
    }
}

async fn connect(server: &Broker, principal: &str) -> async_nats::Client {
    let prefix = DottedNatsToken::new(format!("_INBOX.rex.{principal}")).expect("inbox prefix");
    connect_with_inbox_prefix(&server.config, BOUND, &prefix)
        .await
        .expect("connect")
}

fn subject(method: AdapterMethod) -> String {
    format!("rex.v1.host.host-a.requests.agent.build-agent.RexAdapter.{method}")
}

async fn request_raw<Req: Message>(
    client: &async_nats::Client,
    subject_name: String,
    request: &Req,
) -> Result<async_nats::Message, String> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Content-Type", ContentType::Protobuf.header_value());
    timeout(
        REQUEST_BOUND,
        client.request_with_headers(subject_name, headers, request.encode_to_vec().into()),
    )
    .await
    .map_err(|_| "request timed out".to_owned())?
    .map_err(|error| error.to_string())
}

async fn call_result<Req, Resp>(
    client: &async_nats::Client,
    subject_name: String,
    request: &Req,
) -> Result<Resp, String>
where
    Req: Message,
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let message = request_raw(client, subject_name, request).await?;
    status_codec::decode_reply::<Resp>(message.headers.as_ref(), &message.payload, ContentType::Protobuf)
        .map_err(|error| format!("{error:?}"))
}

async fn call<Req, Resp>(client: &async_nats::Client, subject_name: String, request: &Req) -> Resp
where
    Req: Message,
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    call_result(client, subject_name, request).await.expect("reply")
}

async fn call_error<Req, Resp>(client: &async_nats::Client, subject_name: String, request: &Req) -> ReplyServiceError
where
    Req: Message,
    Resp: Message + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let message = request_raw(client, subject_name, request).await.expect("reply");
    match status_codec::decode_reply::<Resp>(message.headers.as_ref(), &message.payload, ContentType::Protobuf) {
        Err(ReplyError::Service(error)) => error,
        other => panic!("expected service fault, got {other:?}"),
    }
}

fn error_info(error: &ReplyServiceError) -> ErrorInfo {
    error
        .status()
        .details
        .first()
        .and_then(|detail| detail.unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL).ok().flatten())
        .expect("ErrorInfo")
}

async fn subscribe_confirmed(client: &async_nats::Client, subject: &'static str) -> async_nats::Subscriber {
    let subscription = client.subscribe(subject).await.expect("subscription");
    trogon_nats::test_support::confirm_subscribed(client)
        .await
        .expect("confirm subscription");
    subscription
}

async fn wait_for_sessions(client: &async_nats::Client, expected: &[&str]) -> ListSessionsResponse {
    timeout(BOUND, async {
        loop {
            if let Ok(response) = call_result::<_, ListSessionsResponse>(
                client,
                subject(AdapterMethod::ListSessions),
                &ListSessionsRequest::default(),
            )
            .await
            {
                let sessions: Vec<&str> = response
                    .sessions
                    .iter()
                    .filter_map(|session| session.session_id.as_deref())
                    .collect();
                if expected.iter().all(|session| sessions.contains(session)) {
                    return response;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("sessions in projection")
}

async fn stored_events(jetstream: &async_nats::jetstream::Context, subject: &str) -> Vec<EventEnvelope> {
    let stream = jetstream.get_stream("REX_EVENTS").await.expect("stream");
    let last_sequence = stream.get_info().await.expect("stream info").state.last_sequence;
    let mut events = Vec::new();
    for sequence in 1..=last_sequence {
        let Ok(raw) = stream.get_raw_message(sequence).await else {
            continue;
        };
        if raw.subject.as_str() == subject || subject == ">" {
            events.push(EventEnvelope::decode(&mut &raw.payload[..]).expect("event envelope"));
        }
    }
    events
}

async fn wait_for_events(
    jetstream: &async_nats::jetstream::Context,
    subject: &str,
    expected: usize,
) -> Vec<EventEnvelope> {
    timeout(BOUND, async {
        loop {
            let events = stored_events(jetstream, subject).await;
            if events.len() >= expected {
                return events;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("stored events")
}

#[tokio::test]
async fn wired_adapter_round_trips_requests_and_rebuilds_without_losing_events() {
    let server = Broker::start().await;
    let jetstream = server.jetstream().await;
    let mut stream_config = expected_stream_config();
    stream_config.num_replicas = 1;
    jetstream.create_stream(stream_config).await.expect("create stream");

    let rex = FakeRex::start();
    let adapter = Adapter::connect(settings(&server, rex.socket_path.clone()))
        .await
        .expect("connect adapter");
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        adapter
            .run_until(async {
                let _ = shutdown_rx.await;
            })
            .await
    });

    let caller = connect(&server, "agent.build-agent").await;
    wait_for_sessions(&caller, &[SESSION_ID]).await;

    let opened: OpenSessionResponse = call(
        &caller,
        subject(AdapterMethod::OpenSession),
        &OpenSessionRequest {
            display_name: Some("opened".to_owned()),
            idempotency_key: Some("open-1".to_owned()),
            ..OpenSessionRequest::default()
        },
    )
    .await;
    assert_eq!(opened.session_id.as_deref(), Some(OPENED_SESSION_ID));
    assert!(
        rex.request("session.create").expect("session.create")["payload"]["idempotency_key"]
            .as_str()
            .expect("idempotency key")
            .starts_with("rex-nats:")
    );

    rex.send_event(
        1,
        json!({
            "type": "session_created",
            "payload": {"session": {"session_id": EVENT_SESSION_ID, "label": "event"}}
        }),
    );
    wait_for_sessions(&caller, &[SESSION_ID, EVENT_SESSION_ID]).await;
    let event_subject = format!("rex.v1.host.host-a.events.session.{EVENT_SESSION_KEY}.created");
    let event = wait_for_events(&jetstream, &event_subject, 1).await;
    assert_eq!(event.len(), 1);
    assert_eq!(event[0].rex_event_seq, Some(1));

    let mut invalidations = subscribe_confirmed(&caller, "rex.v1.host.host-a.signals.screen_invalidated").await;
    let redraw = json!({
        "type": "session_event",
        "payload": {
            "session_id": SESSION_ID,
            "event": {
                "type": "block_event",
                "payload": {
                    "block_id": OPENED_BLOCK_ID,
                    "creator_name": "com.superlogical.terminal",
                    "name": "screen_invalidated",
                    "payload": {"content": "never published"}
                }
            }
        }
    });
    rex.send_event(2, redraw.clone());
    let invalidated = timeout(BOUND, invalidations.next())
        .await
        .expect("invalidation timeout")
        .expect("invalidation message");
    let invalidated = ScreenInvalidated::decode(&mut &invalidated.payload[..]).expect("decode invalidation");
    assert_eq!(invalidated.session_id.as_deref(), Some(SESSION_ID));
    assert_eq!(invalidated.block_id.as_deref(), Some(OPENED_BLOCK_ID));

    let reset_subject = "rex.v1.host.host-a.events.adapter.state_reset";
    let first_reset = wait_for_events(&jetstream, reset_subject, 1).await;
    assert_eq!(first_reset.len(), 1);
    let first_epoch = first_reset[0].state_epoch.clone().expect("first epoch");

    rex.pause_next_snapshot();
    rex.close_connection();
    rex.wait_for_connections(2).await;
    rex.wait_for_snapshot_read().await;
    rex.send_event(
        11,
        json!({
            "type": "session_created",
            "payload": {"session": {"session_id": REBUILD_SESSION_ID, "label": "during-rebuild"}}
        }),
    );

    // The next live hint confirms the driver saw event 11 before the snapshot resumed.
    rex.send_event(12, redraw);
    timeout(BOUND, invalidations.next())
        .await
        .expect("redraw while paused")
        .expect("redraw signal");

    let error = call_error::<GetStateSnapshotRequest, GetStateSnapshotResponse>(
        &caller,
        subject(AdapterMethod::GetStateSnapshot),
        &GetStateSnapshotRequest::default(),
    )
    .await;
    assert_eq!(error_info(&error).reason, "ADAPTER_RESYNCING");

    rex.release_snapshot();
    let recovered = wait_for_sessions(&caller, &[SESSION_ID, REBUILD_SESSION_ID]).await;
    assert_eq!(recovered.sessions.len(), 2, "the old epoch session must be gone");

    let resets = wait_for_events(&jetstream, reset_subject, 2).await;
    assert_eq!(resets.len(), 2);
    let second_epoch = resets[1].state_epoch.clone().expect("second epoch");
    assert_ne!(first_epoch, second_epoch);
    let stored = stored_events(&jetstream, ">").await;
    for (epoch, seq) in [(&first_epoch, 2), (&second_epoch, 12)] {
        assert!(
            !stored
                .iter()
                .any(|event| event.state_epoch.as_ref() == Some(epoch) && event.rex_event_seq == Some(seq)),
            "screen invalidation {seq} must never reach the durable stream"
        );
    }
    let current: Vec<_> = stored
        .iter()
        .filter(|event| event.state_epoch.as_ref() == Some(&second_epoch))
        .collect();
    assert_eq!(
        current.last().expect("current epoch").event_type.as_deref(),
        Some("started")
    );
    assert_eq!(
        resets[1].source.as_ref().and_then(|source| source.as_known()),
        Some(trogonai_rex_proto::v1::EventSource::Adapter)
    );

    let rebuild_subject = format!("rex.v1.host.host-a.events.session.{REBUILD_SESSION_KEY}.created");
    let rebuild_events = wait_for_events(&jetstream, &rebuild_subject, 1).await;
    assert_eq!(rebuild_events.len(), 1);
    assert_eq!(rebuild_events[0].rex_event_seq, Some(11));
    assert_eq!(rebuild_events[0].state_epoch.as_deref(), Some(second_epoch.as_str()));

    shutdown_tx.send(()).expect("shutdown");
    timeout(BOUND, task)
        .await
        .expect("adapter shutdown")
        .expect("adapter join")
        .expect("adapter run");
}

async fn startup_server() -> Broker {
    let server = Broker::start().await;
    let mut config = expected_stream_config();
    config.num_replicas = 1;
    server
        .jetstream()
        .await
        .create_stream(config)
        .await
        .expect("create stream");
    server
}

#[tokio::test]
async fn review_startup_recovers_when_rex_socket_appears_late() {
    let server = startup_server().await;
    let directory = tempfile::tempdir().expect("tempdir");
    let socket_path = directory.path().join("delayed.sock");
    let connect = Adapter::connect(settings(&server, socket_path.clone()));
    tokio::pin!(connect);
    assert!(
        timeout(Duration::from_millis(500), &mut connect).await.is_err(),
        "exited before Rex became available"
    );
    let rex = FakeRex::start();
    std::os::unix::fs::symlink(&rex.socket_path, &socket_path).expect("expose socket");
    let adapter = timeout(BOUND, connect)
        .await
        .expect("startup timed out")
        .expect("connect");
    assert_eq!(adapter.rex_client.connection().expect("connection").host_id, "host-a");
}

#[tokio::test]
async fn shutdown_interrupts_rex_startup_during_the_handshake() {
    let server = startup_server().await;
    let directory = tempfile::tempdir().expect("tempdir");
    let socket_path = directory.path().join("startup.sock");
    let listener = UnixListener::bind(&socket_path).expect("bind");
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let shutdown = async { shutdown_rx.await.expect("shutdown signal") };
    let startup = Adapter::start_until(settings(&server, socket_path), shutdown);
    tokio::pin!(startup);
    let (_peer, _) = tokio::select! {
        accepted = timeout(BOUND, listener.accept()) => accepted.expect("accept timeout").expect("accept"),
        result = &mut startup => panic!("unexpected early startup result: {result:?}"),
    };
    shutdown_tx.send(()).expect("signal shutdown");
    timeout(REQUEST_BOUND, startup)
        .await
        .expect("startup ignored shutdown")
        .expect("shutdown");
}

#[tokio::test]
async fn invalid_rex_endpoint_stops_startup_without_retry() {
    let server = startup_server().await;
    let directory = tempfile::tempdir().expect("tempdir");
    let socket_path = directory.path().join("startup.sock");
    let _listener = UnixListener::bind(&socket_path).expect("bind");
    let invalid = socket_path.join("child.sock");
    let result = timeout(REQUEST_BOUND, Adapter::connect(settings(&server, invalid)))
        .await
        .expect("permanent failure was retried");
    assert!(matches!(result, Err(rex_nats::AdapterError::Rex(_))));
}

async fn wait_for_discovery(client: &async_nats::Client, instance_id: &str) -> Value {
    timeout(BOUND, async {
        loop {
            if let Ok(reply) = client.request("$SRV.INFO.RexAdapter", bytes::Bytes::new()).await {
                let info: Value = serde_json::from_slice(&reply.payload).expect("service info");
                if info["metadata"]["rex_instance_id"] == instance_id
                    && info["endpoints"]
                        .as_array()
                        .is_some_and(|endpoints| endpoints.len() == 19)
                {
                    return info;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("updated service identity")
}

#[tokio::test]
async fn round2_reconnect_refreshes_discovery_and_host_status() {
    let server = startup_server().await;
    let rex = FakeRex::start();
    let adapter = Adapter::connect(settings(&server, rex.socket_path.clone()))
        .await
        .expect("connect");
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        adapter
            .run_until(async { shutdown_rx.await.expect("shutdown signal") })
            .await
    });
    let caller = connect(&server, "agent.build-agent").await;
    wait_for_sessions(&caller, &[SESSION_ID]).await;
    let original = wait_for_discovery(&caller, "instance-a").await;
    rex.close_connection();
    rex.wait_for_connections(2).await;
    let updated = wait_for_discovery(&caller, "instance-b").await;
    assert_ne!(original["id"], updated["id"]);
    let metadata = &updated["metadata"];
    assert_eq!(metadata["host_alias"], "host-a");
    assert_eq!(metadata["host_id"], "host-b");
    assert_eq!(metadata["rex_version"], "1.1.0");
    assert_eq!(metadata["api_revision"], "31");
    assert_eq!(metadata["api_server_revision"], "32");
    let status: GetHostStatusResponse = call(
        &caller,
        subject(AdapterMethod::GetHostStatus),
        &GetHostStatusRequest::default(),
    )
    .await;
    assert_eq!(status.host_id.as_deref(), metadata["host_id"].as_str());
    assert_eq!(status.rex_instance_id.as_deref(), metadata["rex_instance_id"].as_str());
    assert_eq!(status.rex_version.as_deref(), metadata["rex_version"].as_str());
    assert_eq!(status.api_revision, Some(31));
    assert_eq!(status.api_server_revision, Some(32));
    let _: OpenSessionResponse = call(
        &caller,
        subject(AdapterMethod::OpenSession),
        &OpenSessionRequest::default(),
    )
    .await;
    assert_eq!(
        rex.requests
            .lock()
            .expect("requests")
            .iter()
            .filter(|request| request["method"] == "session.create")
            .count(),
        1
    );
    shutdown_tx.send(()).expect("shutdown");
    timeout(BOUND, task)
        .await
        .expect("adapter shutdown")
        .expect("adapter join")
        .expect("adapter run");
}

#[path = "wired_adapter/real_rex_tests.rs"]
mod real_rex_tests;
#[path = "wired_adapter/startup_telemetry.rs"]
mod startup_telemetry;
#[path = "wired_adapter/subscription_readiness_tests.rs"]
mod subscription_readiness_tests;

#[tokio::test]
async fn rex_contract_startup_exports_failed_stream_validation_before_connecting_to_rex() {
    let server = Broker::start().await;
    let rex = FakeRex::start();
    let result = timeout(
        BOUND,
        Adapter::start_until(settings(&server, rex.socket_path.clone()), std::future::pending()),
    )
    .await
    .expect("missing stream must fail startup");
    assert!(
        matches!(result, Err(rex_nats::AdapterError::Stream(rex_nats::StreamValidationError::Missing(name))) if name == "REX_EVENTS")
    );
    startup_telemetry::assert_validation_failure_exported(&server, &rex.socket_path).await;
    assert_eq!(rex.connections.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn round3_anonymous_broker_is_refused_even_with_configured_credentials() {
    let server = TlsTestServer::start_with_configuration("jetstream {store_dir: \"/data\"}").await;
    let broker = Broker::new(server, &uuid::Uuid::now_v7().simple().to_string());
    let mut config = expected_stream_config();
    config.num_replicas = 1;
    broker
        .jetstream()
        .await
        .create_stream(config)
        .await
        .expect("create stream");
    let rex = FakeRex::start();
    let result = timeout(BOUND, Adapter::connect(settings(&broker, rex.socket_path.clone())))
        .await
        .expect("broker admission");
    assert!(matches!(result, Err(rex_nats::AdapterError::AuthenticationRequired)));
    assert_eq!(rex.connections.load(Ordering::Acquire), 0);
}
