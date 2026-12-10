use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use trogonai_proto::rex::v1::{Principal, ScreenInvalidated};

use super::*;
use crate::event_sink::{EventSinkError, NormalizedEvent, PublishReceipt};
use crate::events::{EventContext, EventNormalizer, key_part};
use crate::projection::{InMemoryProjection, ProjectionState, StateEpoch};
use crate::rex_client::{Reconnect, ReconnectSignal, RexEventStream, RexReply, RexRequest};
use crate::signals::SignalError;

const BOUND: Duration = Duration::from_secs(5);
const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OTHER_SESSION_ID: &str = "session:9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";

type Handler = Arc<dyn Fn(&RexRequest) -> Result<RexReply, RexClientError> + Send + Sync>;

struct FakeRex {
    events: broadcast::Sender<Result<RexEvent, RexClientError>>,
    reconnects: broadcast::Sender<Reconnect>,
    handler: Mutex<Handler>,
    calls: Mutex<Vec<String>>,
    reply_seq: AtomicU64,
    connection: Mutex<RexConnection>,
}

impl FakeRex {
    fn new() -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let (reconnects, _) = broadcast::channel(16);
        let rex = Arc::new(Self {
            events,
            reconnects,
            handler: Mutex::new(Arc::new(|_| {
                Ok(RexReply {
                    seq: 0,
                    payload: json!({}),
                })
            })),
            calls: Mutex::new(Vec::new()),
            reply_seq: AtomicU64::new(0),
            connection: Mutex::new(connection()),
        });
        rex.set_sessions(&[SESSION_ID]);
        rex
    }

    /// Serves a Rex that holds the given sessions, each with no blocks.
    fn set_sessions(&self, sessions: &[&str]) {
        let sessions: Vec<Value> = sessions
            .iter()
            .map(|session_id| json!({"session_id": session_id, "label": "work"}))
            .collect();
        self.set_handler(move |request| match request.method.as_str() {
            "session.list" => Ok(json!({ "sessions": sessions })),
            "session.view" => Ok(view_payload(
                request.payload["session_id"].as_str().unwrap_or_default(),
                1,
            )),
            "session.list_blocks" => Ok(json!({"blocks": []})),
            _ => Ok(json!({})),
        });
    }

    fn set_handler<F>(&self, handler: F)
    where
        F: Fn(&RexRequest) -> Result<Value, RexClientError> + Send + Sync + 'static,
    {
        *self.handler.lock().expect("handler") =
            Arc::new(move |request| handler(request).map(|payload| RexReply { seq: 0, payload }));
    }

    #[allow(dead_code)]
    fn set_reply_seq(&self, seq: u64) {
        self.reply_seq.store(seq, Ordering::SeqCst);
    }

    /// Makes the next connection reach a different Rex instance.
    fn set_connection(&self, connection: RexConnection) {
        *self.connection.lock().expect("connection") = connection;
    }

    fn send(&self, seq: u64, payload: Value) {
        let _ = self.events.send(Ok(RexEvent { seq, payload }));
    }

    fn send_error(&self, error: RexClientError) {
        let _ = self.events.send(Err(error));
    }

    fn reconnect(&self, generation: u64) {
        let _ = self.reconnects.send(Reconnect {
            generation,
            reason: "connection reset".to_owned(),
        });
    }

    fn calls(&self, method: &str) -> usize {
        self.calls
            .lock()
            .expect("calls")
            .iter()
            .filter(|call| call.as_str() == method)
            .count()
    }
}

#[async_trait]
impl RexClient for FakeRex {
    async fn connect(&self) -> Result<RexConnection, RexClientError> {
        Ok(self.connection.lock().expect("connection").clone())
    }

    async fn call(&self, request: RexRequest) -> Result<RexReply, RexClientError> {
        self.calls
            .lock()
            .expect("calls")
            .push(request.method.as_str().to_owned());
        let handler = self.handler.lock().expect("handler").clone();
        handler(&request).map(|reply| RexReply {
            seq: self.reply_seq.load(Ordering::SeqCst),
            ..reply
        })
    }

    async fn subscribe_events(&self) -> Result<RexEventStream, RexClientError> {
        let receiver = self.events.subscribe();
        Ok(Box::pin(stream::unfold(receiver, |mut receiver| async move {
            match receiver.recv().await {
                Ok(item) => Some((item, receiver)),
                Err(broadcast::error::RecvError::Lagged(_)) => Some((Err(RexClientError::EventStreamEnded), receiver)),
                Err(broadcast::error::RecvError::Closed) => None,
            }
        })))
    }

    fn reconnect_signal(&self) -> ReconnectSignal {
        let receiver = self.reconnects.subscribe();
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
        Some(self.connection.lock().expect("connection").clone())
    }
}

#[derive(Clone, Default)]
struct FakeSink {
    events: Arc<Mutex<Vec<NormalizedEvent>>>,
    next_sequence: Arc<AtomicU64>,
    fail: Arc<AtomicBool>,
}

impl FakeSink {
    fn events(&self) -> Vec<NormalizedEvent> {
        self.events.lock().expect("sink").clone()
    }

    /// Counts published events whose subject ends with `suffix`, for example
    /// `adapter.state_reset`.
    fn count(&self, suffix: &str) -> usize {
        self.events()
            .iter()
            .filter(|event| event.subject.to_string().ends_with(suffix))
            .count()
    }
}

#[async_trait]
impl EventSink for FakeSink {
    async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, EventSinkError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(EventSinkError::AckTimeout);
        }
        let mut events = self.events.lock().expect("sink");
        let stream_sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        events.push(event);
        Ok(PublishReceipt {
            stream_sequence,
            duplicate: false,
        })
    }
}

#[derive(Clone, Copy, Default)]
struct NoSignals;

#[async_trait]
impl SignalPublisher for NoSignals {
    async fn heartbeat(&self, _host: &HostAlias, _heartbeat: &Heartbeat) -> Result<(), SignalError> {
        Ok(())
    }

    async fn screen_invalidated(&self, _host: &HostAlias, _invalidated: &ScreenInvalidated) -> Result<(), SignalError> {
        Ok(())
    }
}

fn connection() -> RexConnection {
    RexConnection {
        host_id: "rex-host-a".to_owned(),
        rex_instance_id: "instance-1".to_owned(),
        api_revision: 31,
        max_message_bytes: 1_048_576,
    }
}

fn view_payload(session_id: &str, revision: u64) -> Value {
    json!({
        "session_id": session_id,
        "label": "work",
        "revision": revision,
        "active_window_id": null,
        "windows": []
    })
}

fn not_found() -> RexClientError {
    RexClientError::Rex {
        code: "session_not_found".to_owned(),
        status: 404,
    }
}

fn session_created(session_id: &str) -> Value {
    json!({
        "type": "session_created",
        "payload": {"session": {"session_id": session_id, "label": "event"}}
    })
}

fn session_destroyed(session_id: &str) -> Value {
    json!({"type": "session_destroyed", "payload": {"session_id": session_id}})
}

fn session_event(session_id: &str, event_type: &str, payload: Value) -> Value {
    json!({
        "type": "session_event",
        "payload": {"session_id": session_id, "event": {"type": event_type, "payload": payload}}
    })
}

/// Serves `SESSION_ID` as destroyed: every session-scoped read answers
/// `session_not_found`, as Rex 1.0.1 does right after CloseSession.
fn serve_destroyed_session(rex: &FakeRex) {
    rex.set_handler(|request| {
        let session_id = request.payload["session_id"].as_str().unwrap_or_default();
        match request.method.as_str() {
            "session.list" => Ok(json!({"sessions": []})),
            _ if session_id == SESSION_ID => Err(not_found()),
            "session.view" => Ok(view_payload(session_id, 1)),
            "session.list_blocks" => Ok(json!({"blocks": []})),
            _ => Ok(json!({})),
        }
    });
}

/// The reasons of every `adapter.state_reset` the driver published, in order.
fn reset_reasons(sink: &FakeSink) -> Vec<String> {
    sink.events()
        .iter()
        .filter_map(|event| match &event.envelope.data {
            Some(trogonai_proto::rex::v1::event_envelope::Data::AdapterStateReset(reset)) => reset.reason.clone(),
            _ => None,
        })
        .collect()
}

struct Running {
    projection: Arc<InMemoryProjection>,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), AdapterError>>,
}

impl Running {
    async fn stop(mut self) -> Result<(), AdapterError> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        tokio::time::timeout(BOUND, self.task)
            .await
            .expect("driver stops")
            .expect("driver join")
    }

    fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    async fn wait_until(&self, what: &str, condition: impl Fn(&InMemoryProjection) -> bool) {
        let projection = self.projection.clone();
        let reached = tokio::time::timeout(BOUND, async {
            loop {
                if condition(&projection) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(
            reached.is_ok(),
            "timed out waiting for {what}; driver finished: {}",
            self.is_finished()
        );
    }

    async fn wait_live(&self) {
        self.wait_until("a live projection", |projection| {
            projection.state() == ProjectionState::Live
        })
        .await;
    }
}

fn start(rex: Arc<FakeRex>, sink: Arc<FakeSink>) -> Running {
    let projection = Arc::new(InMemoryProjection::new(
        StateEpoch::new("epoch-0").expect("epoch"),
        "instance-1",
    ));
    let normalizer = EventNormalizer::new(
        EventContext {
            host: HostAlias::new("host-a").expect("host"),
            rex_host_id: "rex-host-a".to_owned(),
            rex_instance_id: "instance-1".to_owned(),
            state_epoch: StateEpoch::new("epoch-0").expect("epoch"),
            connection_generation: 0,
            producer: Principal {
                kind: Some("service".to_owned()),
                id: Some("rex-nats".to_owned()),
            },
        },
        SystemClock,
    );
    let pipeline = Arc::new(EventPipeline::new(sink, projection.clone(), normalizer, "adapter-1"));
    let driver = EventDriver {
        pipeline,
        rex_client: rex,
        signals: NoSignals,
        host_alias: HostAlias::new("host-a").expect("host"),
        adapter_instance: "adapter-1".to_owned(),
        rex_version: "1.0.1".to_owned(),
        connection: connection(),
        heartbeat_interval: Duration::from_secs(3600),
    };
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut shutdown = Box::pin(async move {
            let _ = shutdown_rx.await;
        });
        driver.run(&mut shutdown).await
    });
    Running {
        projection,
        shutdown: Some(shutdown_tx),
        task,
    }
}

#[tokio::test]
async fn driver_rebuilds_then_applies_live_events() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    assert_eq!(running.projection.session_ids(), vec![SESSION_ID.to_owned()]);

    rex.send(1, session_created(OTHER_SESSION_ID));
    running
        .wait_until("the live session", |projection| {
            projection.session_ids().contains(&OTHER_SESSION_ID.to_owned())
        })
        .await;
    assert_eq!(sink.count("adapter.state_reset"), 1);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn rebuild_failure_is_retried_until_rex_answers() {
    let rex = FakeRex::new();
    let failures = Arc::new(AtomicU64::new(2));
    let remaining = failures.clone();
    rex.set_handler(move |request| match request.method.as_str() {
        "session.list" if remaining.load(Ordering::SeqCst) > 0 => {
            remaining.fetch_sub(1, Ordering::SeqCst);
            Err(RexClientError::Timeout)
        }
        "session.list" => Ok(json!({"sessions": [{"session_id": SESSION_ID, "label": "work"}]})),
        "session.view" => Ok(view_payload(SESSION_ID, 1)),
        "session.list_blocks" => Ok(json!({"blocks": []})),
        _ => Ok(json!({})),
    });
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());

    running.wait_live().await;
    assert!(!running.is_finished(), "a failed rebuild must not stop the driver");
    assert_eq!(rex.calls("session.list"), 3);
    assert_eq!(running.projection.session_ids(), vec![SESSION_ID.to_owned()]);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn rebuild_skips_a_session_destroyed_while_reading_it() {
    let rex = FakeRex::new();
    rex.set_handler(|request| {
        let session_id = request.payload["session_id"].as_str().unwrap_or_default();
        match request.method.as_str() {
            "session.list" => Ok(json!({"sessions": [
                {"session_id": SESSION_ID, "label": "work"},
                {"session_id": OTHER_SESSION_ID, "label": "gone"},
            ]})),
            "session.view" | "session.list_blocks" if session_id == OTHER_SESSION_ID => Err(not_found()),
            "session.view" => Ok(view_payload(session_id, 1)),
            "session.list_blocks" => Ok(json!({"blocks": []})),
            _ => Ok(json!({})),
        }
    });
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());

    running.wait_live().await;
    assert_eq!(running.projection.session_ids(), vec![SESSION_ID.to_owned()]);
    assert_eq!(sink.count("adapter.state_reset"), 1);
    running.stop().await.expect("driver result");
}

async fn assert_session_closes_cleanly(events: Vec<Value>) {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;

    serve_destroyed_session(&rex);
    for (seq, payload) in (1..).zip(events) {
        rex.send(seq, payload);
    }
    rex.send(10, session_created(OTHER_SESSION_ID));
    running
        .wait_until("the event after the closed session", |projection| {
            projection.session_ids().contains(&OTHER_SESSION_ID.to_owned())
        })
        .await;

    assert!(!running.is_finished(), "a destroyed session must not stop the driver");
    assert_eq!(running.projection.session_ids(), vec![OTHER_SESSION_ID.to_owned()]);
    assert_eq!(running.projection.state(), ProjectionState::Live);
    assert_eq!(reset_reasons(&sink), vec!["adapter_start".to_owned()]);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn live_event_session_not_found_before_session_destroyed() {
    assert_session_closes_cleanly(vec![
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
        session_event(SESSION_ID, "block_created", json!({"block_id": "block:closing"})),
        session_destroyed(SESSION_ID),
    ])
    .await;
}

#[tokio::test]
async fn live_event_session_not_found_after_session_destroyed() {
    assert_session_closes_cleanly(vec![
        session_destroyed(SESSION_ID),
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
        session_event(SESSION_ID, "block_created", json!({"block_id": "block:closing"})),
    ])
    .await;
}

#[tokio::test]
async fn live_event_that_cannot_be_normalized_is_skipped() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;

    rex.send(1, json!({"type": "session_event", "payload": {"unexpected": true}}));
    rex.send(2, session_created(OTHER_SESSION_ID));
    running
        .wait_until("the event after the malformed one", |projection| {
            projection.session_ids().contains(&OTHER_SESSION_ID.to_owned())
        })
        .await;

    assert!(!running.is_finished(), "a malformed event must not stop the driver");
    assert_eq!(running.projection.state(), ProjectionState::Live);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn live_event_enrichment_failure_rebuilds_state() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;

    let failing = Arc::new(AtomicBool::new(true));
    let fail = failing.clone();
    rex.set_handler(move |request| match request.method.as_str() {
        "session.view" if fail.swap(false, Ordering::SeqCst) => Err(RexClientError::Timeout),
        "session.list" => Ok(json!({"sessions": [{"session_id": SESSION_ID, "label": "work"}]})),
        "session.view" => Ok(view_payload(SESSION_ID, 3)),
        "session.list_blocks" => Ok(json!({"blocks": []})),
        _ => Ok(json!({})),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 3})),
    );
    running
        .wait_until("a rebuild after the enrichment failure", |projection| {
            projection.state() == ProjectionState::Live && reset_reasons(&sink).len() == 2
        })
        .await;

    assert!(!running.is_finished(), "an enrichment failure must not stop the driver");
    assert_eq!(
        reset_reasons(&sink),
        vec!["adapter_start".to_owned(), "rex_event_gap".to_owned()]
    );
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn live_event_publish_failure_rebuilds_state() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;

    sink.fail.store(true, Ordering::SeqCst);
    rex.send(1, session_created(OTHER_SESSION_ID));
    running
        .wait_until("a resyncing projection", |projection| {
            projection.state() != ProjectionState::Live
        })
        .await;
    rex.set_sessions(&[SESSION_ID, OTHER_SESSION_ID]);
    sink.fail.store(false, Ordering::SeqCst);
    running
        .wait_until("a rebuild after the publish failure", |projection| {
            projection.state() == ProjectionState::Live && reset_reasons(&sink).len() == 2
        })
        .await;

    assert!(!running.is_finished(), "a publish failure must not stop the driver");
    assert_eq!(
        reset_reasons(&sink),
        vec!["adapter_start".to_owned(), "publish_failure".to_owned()]
    );
    let mut sessions = running.projection.session_ids();
    sessions.sort();
    assert_eq!(sessions, vec![SESSION_ID.to_owned(), OTHER_SESSION_ID.to_owned()]);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn event_dropped_starts_a_new_epoch() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let first_epoch = running.projection.state_epoch();

    rex.set_sessions(&[SESSION_ID, OTHER_SESSION_ID]);
    rex.send(1, json!({"type": "event_dropped", "payload": {}}));
    running
        .wait_until("a rebuild after the dropped events", |projection| {
            projection.state() == ProjectionState::Live && reset_reasons(&sink).len() == 2
        })
        .await;

    assert_eq!(
        reset_reasons(&sink),
        vec!["adapter_start".to_owned(), "rex_event_gap".to_owned()]
    );
    assert_ne!(running.projection.state_epoch(), first_epoch);
    let mut sessions = running.projection.session_ids();
    sessions.sort();
    assert_eq!(sessions, vec![SESSION_ID.to_owned(), OTHER_SESSION_ID.to_owned()]);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn session_resync_required_keeps_snapshots_available() {
    use crate::projection::{Projection, SnapshotRequest};
    use crate::subjects::SessionKey;

    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;

    // A view Rex cannot describe in full becomes session.resync_required.
    rex.set_handler(|request| match request.method.as_str() {
        "session.view" => Ok(json!({})),
        _ => Ok(json!({})),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
    );
    rex.send(2, session_created(OTHER_SESSION_ID));
    running
        .wait_until("the event after the resync notice", |projection| {
            projection.session_ids().contains(&OTHER_SESSION_ID.to_owned())
        })
        .await;
    assert_eq!(sink.count("resync_required"), 1);

    assert_eq!(running.projection.state(), ProjectionState::Live);
    running
        .projection
        .snapshot(SnapshotRequest::first_page())
        .await
        .expect("host snapshot");
    running
        .projection
        .snapshot(SnapshotRequest {
            session: Some(SessionKey::new(key_part(SESSION_ID)).expect("key")),
            snapshot_id: None,
            part: 0,
        })
        .await
        .expect("session snapshot");
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn reconnect_publishes_new_connection_events_only_in_the_new_epoch() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let published_before_drop = sink.events().len();

    rex.send_error(RexClientError::Connect("connection reset".to_owned()));
    running
        .wait_until("a resyncing projection after the drop", |projection| {
            projection.state() != ProjectionState::Live
        })
        .await;

    // The new connection's first event reaches the old subscription before
    // the driver sees the reconnect signal.
    rex.set_sessions(&[SESSION_ID, OTHER_SESSION_ID]);
    rex.send(1, session_created(OTHER_SESSION_ID));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        sink.events().len(),
        published_before_drop,
        "nothing may be published in the old epoch after the drop"
    );

    rex.reconnect(2);
    running
        .wait_until("a rebuild after the reconnect", |projection| {
            projection.state() == ProjectionState::Live && reset_reasons(&sink).len() == 2
        })
        .await;
    assert_eq!(
        reset_reasons(&sink),
        vec!["adapter_start".to_owned(), "rex_reconnect".to_owned()]
    );
    let mut sessions = running.projection.session_ids();
    sessions.sort();
    assert_eq!(sessions, vec![SESSION_ID.to_owned(), OTHER_SESSION_ID.to_owned()]);
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn reconnect_to_a_restarted_rex_publishes_its_new_identity() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let published_before_restart = sink.events().len();

    rex.send_error(RexClientError::Connect("connection reset".to_owned()));
    rex.set_connection(RexConnection {
        host_id: "rex-host-b".to_owned(),
        rex_instance_id: "instance-2".to_owned(),
        api_revision: 32,
        max_message_bytes: 1_048_576,
    });
    rex.reconnect(2);
    running
        .wait_until("a rebuild after the reconnect", |projection| {
            projection.state() == ProjectionState::Live && reset_reasons(&sink).len() == 2
        })
        .await;

    let events = sink.events();
    let rebuilt = &events[published_before_restart..];
    assert!(!rebuilt.is_empty(), "the rebuild publishes a new baseline");
    for event in rebuilt {
        assert_eq!(event.envelope.host_id.as_deref(), Some("rex-host-b"));
        assert_eq!(event.envelope.rex_instance_id.as_deref(), Some("instance-2"));
    }
    let started = rebuilt
        .iter()
        .find_map(|event| match &event.envelope.data {
            Some(trogonai_proto::rex::v1::event_envelope::Data::AdapterStarted(started)) => Some(started.clone()),
            _ => None,
        })
        .expect("adapter.started in the new epoch");
    assert_eq!(started.host_id.as_deref(), Some("rex-host-b"));
    assert_eq!(started.rex_instance_id.as_deref(), Some("instance-2"));
    assert_eq!(started.api_revision, Some(32));
    running.stop().await.expect("driver result");
}
