use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use buffa::Message;
use futures_util::stream;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;
use trogonai_proto::rex::v1::{HostSnapshot, Principal, ScreenInvalidated, event_envelope};

use super::*;
use crate::event_sink::{EventSinkError, NormalizedEvent, PublishReceipt};
use crate::events::{EventContext, EventNormalizer, key_part};
use crate::projection::{
    InMemoryProjection, ProjectionError, ProjectionState, SnapshotRequest, StateEpoch, StateSource,
};
use crate::rex_client::{Reconnect, ReconnectSignal, RexEventStream, RexReply, RexRequest};
use crate::signals::SignalError;
use crate::subjects::{EventKind, SessionKey};

const BOUND: Duration = Duration::from_secs(5);
const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OTHER_SESSION_ID: &str = "session:9f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";

type Handler = Arc<dyn Fn(&RexRequest) -> Result<RexReply, RexClientError> + Send + Sync>;

struct FakeRex {
    events: broadcast::Sender<Result<RexEvent, RexClientError>>,
    reconnects: broadcast::Sender<Reconnect>,
    handler: Mutex<Handler>,
    pause_list: AtomicBool,
    resume: tokio::sync::Notify,
    received: Arc<AtomicU64>,
    calls: Mutex<Vec<String>>,
    reply_seq: AtomicU64,
    connection: Mutex<RexConnection>,
    generation: AtomicU64,
    observed_generation: AtomicU64,
    reconnect_on_subscribe: AtomicBool,
}

impl FakeRex {
    fn new() -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let (reconnects, _) = broadcast::channel(16);
        let rex = Arc::new(Self {
            events,
            reconnects,
            pause_list: AtomicBool::new(false),
            resume: tokio::sync::Notify::new(),
            received: Arc::new(AtomicU64::new(0)),
            handler: Mutex::new(Arc::new(|_| {
                Ok(RexReply {
                    seq: 0,
                    payload: json!({}),
                })
            })),
            calls: Mutex::new(Vec::new()),
            reply_seq: AtomicU64::new(0),
            connection: Mutex::new(connection()),
            generation: AtomicU64::new(1),
            observed_generation: AtomicU64::new(0),
            reconnect_on_subscribe: AtomicBool::new(false),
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
        self.generation.store(generation, Ordering::SeqCst);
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
        if request.method.as_str() == "server.version" {
            let generation = self.generation.load(Ordering::SeqCst);
            return Ok(RexReply {
                seq: self.reply_seq.load(Ordering::SeqCst),
                payload: json!({"rex_version": format!("1.0.{generation}"), "api_revision": 33}),
            });
        }
        if request.method.as_str() == "session.list" && self.pause_list.swap(false, Ordering::SeqCst) {
            self.resume.notified().await;
        }
        let handler = self.handler.lock().expect("handler").clone();
        handler(&request).map(|reply| RexReply {
            seq: self.reply_seq.load(Ordering::SeqCst),
            ..reply
        })
    }

    async fn subscribe_events(&self) -> Result<RexEventStream, RexClientError> {
        let receiver = self.events.subscribe();
        if self.reconnect_on_subscribe.swap(false, Ordering::SeqCst) {
            self.send_error(RexClientError::Connect("subscription race".to_owned()));
            self.reconnect(2);
        }
        Ok(Box::pin(stream::unfold(
            (receiver, self.received.clone()),
            |(mut receiver, received)| async move {
                match receiver.recv().await {
                    Ok(item) => {
                        received.fetch_add(1, Ordering::SeqCst);
                        Some((item, (receiver, received)))
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        Some((Err(RexClientError::EventStreamEnded), (receiver, received)))
                    }
                    Err(broadcast::error::RecvError::Closed) => None,
                }
            },
        )))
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

    fn connection_generation(&self) -> Option<u64> {
        let generation = self.generation.load(Ordering::SeqCst);
        self.observed_generation.store(generation, Ordering::SeqCst);
        (generation != 0).then_some(generation)
    }
}

#[derive(Clone, Default)]
struct FakeSink {
    events: Arc<Mutex<Vec<NormalizedEvent>>>,
    next_sequence: Arc<AtomicU64>,
    fail: Arc<AtomicBool>,
    pause_ack: Arc<Mutex<Option<EventKind>>>,
    release_ack: Arc<tokio::sync::Notify>,
}

impl FakeSink {
    fn pause(&self, kind: EventKind) {
        *self.pause_ack.lock().expect("pause") = Some(kind);
    }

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
        let pause = self
            .pause_ack
            .lock()
            .expect("pause")
            .take_if(|kind| *kind == event.subject.event());
        let stream_sequence = self.next_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        self.events.lock().expect("sink").push(event);
        if pause.is_some() {
            self.release_ack.notified().await;
        }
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
    start_with_signals(rex, sink, NoSignals)
}

fn start_with_signals(rex: Arc<FakeRex>, sink: Arc<FakeSink>, signals: impl SignalPublisher + 'static) -> Running {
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
        signals,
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
async fn live_view_enrichment_advances_the_published_view_and_snapshot_to_the_reply_revision() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    assert_eq!(running.projection.session_revision(SESSION_ID), Some(1));

    // Rex can advance again between the notice and the session.view read.
    rex.set_handler(|request| match request.method.as_str() {
        "session.view" => Ok(view_payload(SESSION_ID, 3)),
        _ => Err(not_found()),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
    );
    running
        .wait_until("enriched session view", |p| p.session_revision(SESSION_ID) == Some(3))
        .await;

    let events = sink.events();
    let event = &events.last().expect("live event").envelope;
    assert_eq!(event.rex_event_seq, Some(1));
    assert_eq!(event.session_revision, Some(3));
    let Some(event_envelope::Data::SessionViewChanged(changed)) = &event.data else {
        panic!("expected a replacement session view");
    };
    assert_eq!(changed.view.as_option().expect("view").revision, Some(3));
    let mut page = running
        .projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("host snapshot");
    let snapshot = HostSnapshot::decode(&mut page.payload).expect("decode");
    assert_eq!(snapshot.sessions[0].session_revision, Some(3));
    assert_eq!(snapshot.sessions[0].view.as_option().expect("view").revision, Some(3));
    running.stop().await.expect("driver result");
}

#[tokio::test]
async fn review_session_resync_required_rebuilds_the_stale_view() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let views = AtomicU64::new(0);
    rex.set_handler(move |request| match request.method.as_str() {
        "session.view" => match views.fetch_add(1, Ordering::SeqCst) {
            0 => Ok(json!({"session_id": SESSION_ID, "windows": []})),
            1 => Ok(view_payload(SESSION_ID, 1)),
            _ => Ok(view_payload(SESSION_ID, 2)),
        },
        "session.list" => Ok(json!({"sessions": [{"session_id": SESSION_ID}]})),
        "session.list_blocks" => Ok(json!({"blocks": []})),
        _ => Ok(json!({})),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
    );
    running
        .wait_until("fresh view after the resync notice", |projection| {
            projection.state() == ProjectionState::Live
                && projection.held_state(SESSION_ID, None).session_revision == Some(2)
        })
        .await;
    assert_eq!(sink.count("resync_required"), 1);
    assert_eq!(
        sink.count("adapter.started"),
        1,
        "a session repair must preserve the epoch"
    );
    running
        .projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("fresh host snapshot");
    running
        .projection
        .snapshot(SnapshotRequest {
            session: Some(SessionKey::new(key_part(SESSION_ID)).expect("key")),
            ..SnapshotRequest::test_page()
        })
        .await
        .expect("fresh session snapshot");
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

async fn paused_rebuild() -> (Arc<FakeRex>, Arc<FakeSink>, Running) {
    let rex = FakeRex::new();
    rex.pause_list.store(true, Ordering::SeqCst);
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running
        .wait_until("paused session.list", |_| rex.calls("session.list") == 1)
        .await;
    (rex, sink, running)
}

#[tokio::test]
async fn review_rebuild_catches_up_before_publishing_started() {
    let (rex, sink, running) = paused_rebuild().await;
    rex.send(1, session_created(OTHER_SESSION_ID));
    running
        .wait_until("buffered session", |_| rex.received.load(Ordering::SeqCst) == 1)
        .await;
    rex.resume.notify_one();
    running
        .wait_until("session and live", |p| {
            p.state() == ProjectionState::Live && p.session_ids().len() == 2
        })
        .await;
    assert_eq!(
        sink.events().last().expect("last").subject.event(),
        crate::subjects::EventKind::AdapterStarted
    );
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn review_rebuild_disconnected_during_snapshot_never_announces_old_epoch() {
    let (rex, sink, running) = paused_rebuild().await;
    rex.send_error(RexClientError::Connect("dropped".to_owned()));
    running
        .wait_until("driver observed disconnect", |_| {
            rex.received.load(Ordering::SeqCst) == 1
        })
        .await;
    rex.resume.notify_one();
    rex.reconnect(2);
    running
        .wait_until("replacement snapshot", |p| {
            rex.calls("session.list") >= 2 && p.state() == ProjectionState::Live
        })
        .await;
    assert_eq!(sink.count("adapter.started"), 1);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn review_rebuild_buffer_overflow_requires_a_fresh_baseline() {
    let (rex, sink, running) = paused_rebuild().await;
    for seq in 1..=257 {
        rex.send(seq, session_created(OTHER_SESSION_ID));
        if seq % 64 == 0 || seq == 257 {
            running
                .wait_until("driver received batch", |_| rex.received.load(Ordering::SeqCst) == seq)
                .await;
        }
    }
    rex.resume.notify_one();
    running
        .wait_until("a new baseline after overflow", |_| rex.calls("session.list") >= 2)
        .await;
    running
        .wait_until("a retry after a baseline older than the discarded events", |_| {
            rex.calls("session.list") >= 3
        })
        .await;
    assert_eq!(sink.count("adapter.started"), 0);
    rex.set_reply_seq(257);
    running.wait_live().await;
    assert_eq!(sink.count("adapter.started"), 1);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn review_rebuild_retries_transient_terminal_reads_before_announcing_live() {
    for method in [
        "com.superlogical.terminal.pwd",
        "com.superlogical.terminal.process",
        "com.superlogical.terminal.program_status",
    ] {
        let rex = FakeRex::new();
        let first = AtomicBool::new(true);
        rex.set_handler(move |request| match request.method.as_str() {
            "session.list" => Ok(json!({"sessions":[{"session_id":SESSION_ID}]})),
            "session.view" => Ok(view_payload(SESSION_ID, 1)),
            "session.list_blocks" => Ok(json!({"blocks":[{"block_id": format!("block:{}",key_part(SESSION_ID)), "creator_name":"com.superlogical.terminal"}]})),
            name if name==method && first.swap(false,Ordering::SeqCst) => Err(RexClientError::Timeout),
            _ => Ok(json!({})),
        });
        let sink = Arc::new(FakeSink::default());
        let running = start(rex.clone(), sink.clone());
        running.wait_live().await;
        assert_eq!(rex.calls(method), 2, "{method} must retry");
        assert_eq!(sink.count("adapter.started"), 1);
        running.stop().await.expect("stop");
    }
}

struct StalledSignals;
#[async_trait]
impl SignalPublisher for StalledSignals {
    async fn heartbeat(&self, _: &HostAlias, _: &Heartbeat) -> Result<(), SignalError> {
        std::future::pending().await
    }
    async fn screen_invalidated(&self, _: &HostAlias, _: &ScreenInvalidated) -> Result<(), SignalError> {
        std::future::pending().await
    }
}

#[tokio::test]
async fn review_stalled_signals_do_not_block_durable_events_or_shutdown() {
    let rex = FakeRex::new();
    let running = start_with_signals(rex.clone(), Arc::new(FakeSink::default()), StalledSignals);
    running.wait_live().await;
    for seq in 1..=100 {
        rex.send(
            seq,
            json!({"type":"screen_invalidated","payload":{"session_id":SESSION_ID,"block_id":"block:one"}}),
        );
    }
    rex.send(101, session_created(OTHER_SESSION_ID));
    running
        .wait_until("durable event after stalled signals", |p| p.session_ids().len() == 2)
        .await;
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn review_rebuild_skips_a_terminal_that_vanished_during_the_read() {
    let rex = FakeRex::new();
    rex.set_handler(|request| match request.method.as_str() {
        "session.list" => Ok(json!({"sessions":[{"session_id":SESSION_ID}]})),
        "session.view" => Ok(view_payload(SESSION_ID, 1)),
        "session.list_blocks" => Ok(json!({"blocks":[{"block_id": format!("block:{}",key_part(SESSION_ID)), "creator_name":"com.superlogical.terminal"}]})),
        "com.superlogical.terminal.pwd" => Err(RexClientError::Rex{code:"block_not_found".to_owned(),status:404}),
        _ => Ok(json!({})),
    });
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    assert_eq!(rex.calls("session.list"), 1);
    assert!(
        !sink
            .events()
            .iter()
            .any(|event| event.subject.event() == crate::subjects::EventKind::BlockCreated)
    );
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_malformed_inventory_fails_the_entire_read() {
    for (method, invalid) in [
        ("session.list", json!({})),
        ("session.list", json!({"sessions":[{}]})),
        ("session.view", json!({"session_id":SESSION_ID,"windows":[]})),
        (
            "session.view",
            json!({"session_id":SESSION_ID,"revision":1,"windows":{}}),
        ),
        (
            "session.view",
            json!({"session_id":SESSION_ID,"revision":1,"windows":[{}]}),
        ),
        ("session.list_blocks", json!({"blocks":false})),
        ("session.list_blocks", json!({"blocks":[{}]})),
    ] {
        let rex = FakeRex::new();
        rex.set_handler(move |request| match request.method.as_str() {
            name if name == method => Ok(invalid.clone()),
            "session.list" => Ok(json!({"sessions":[{"session_id":SESSION_ID}]})),
            "session.view" => Ok(view_payload(SESSION_ID, 1)),
            "session.list_blocks" => Ok(json!({"blocks":[]})),
            "server.version" => Ok(json!({"version":"1.0.0","api_revision":31})),
            _ => Err(not_found()),
        });
        let source = RexClientStateSource::new(rex, connection(), "1.0.0", 31);
        assert!(
            source.read_state().await.is_err(),
            "{method} must fail on malformed inventory"
        );
    }
}

#[tokio::test]
async fn round2_reconnect_during_subscription_is_observed() {
    let rex = FakeRex::new();
    rex.reconnect_on_subscribe.store(true, Ordering::SeqCst);
    let sink = Arc::new(FakeSink::default());
    let running = start(rex, sink.clone());
    running.wait_live().await;
    assert_eq!(reset_reasons(&sink), ["rex_reconnect"]);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_reconnect_refreshes_the_server_release() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    rex.reconnect(2);
    running
        .wait_until("replacement generation", |p| {
            p.state() == ProjectionState::Live && sink.count("adapter.started") == 2
        })
        .await;
    let versions: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event.envelope.data {
            Some(trogonai_proto::rex::v1::event_envelope::Data::AdapterStarted(started)) => started.rex_version,
            _ => None,
        })
        .collect();
    assert_eq!(versions, ["1.0.1", "1.0.2"]);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_stale_read_is_rejected_before_publishing_reset() {
    let (rex, sink, running) = paused_rebuild().await;
    rex.generation.store(2, Ordering::SeqCst);
    rex.resume.notify_one();
    running
        .wait_until("generation change before notification", |_| {
            rex.observed_generation.load(Ordering::SeqCst) == 2
        })
        .await;
    assert!(sink.events().is_empty());
    assert_ne!(running.projection.state(), ProjectionState::Live);
    rex.reconnect(2);
    running.wait_live().await;
    assert_eq!(reset_reasons(&sink), ["rex_reconnect"]);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_reset_ack_from_superseded_generation_cannot_publish_baseline() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    sink.pause(EventKind::AdapterStateReset);
    let running = start(rex.clone(), sink.clone());
    running
        .wait_until("unacknowledged reset", |_| sink.count("adapter.state_reset") == 1)
        .await;
    rex.generation.store(2, Ordering::SeqCst);
    sink.release_ack.notify_one();
    running
        .wait_until("generation change after reset", |_| {
            rex.observed_generation.load(Ordering::SeqCst) == 2
        })
        .await;
    assert_eq!(sink.events().len(), 1);
    assert!(running.projection.session_ids().is_empty());
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round2_reconnect_during_started_ack_keeps_old_epoch_unavailable() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    sink.pause(EventKind::AdapterStarted);
    let running = start(rex.clone(), sink.clone());
    running
        .wait_until("unacknowledged started", |_| sink.count("adapter.started") == 1)
        .await;
    let old = running.projection.state_epoch();
    assert_ne!(running.projection.state(), ProjectionState::Live);
    rex.reconnect(2);
    running
        .wait_until("replacement live without an old ack", |p| {
            p.state() == ProjectionState::Live && p.state_epoch() != old
        })
        .await;
    let started: Vec<_> = sink
        .events()
        .into_iter()
        .filter(|event| event.subject.event() == EventKind::AdapterStarted)
        .map(|event| event.envelope.state_epoch.expect("epoch"))
        .collect();
    assert_eq!(started, [old.to_string(), running.projection.state_epoch().to_string()]);
    running.stop().await.expect("stop");
}

async fn paused_catch_up() -> (Arc<FakeRex>, Arc<FakeSink>, Running) {
    let (rex, sink, running) = paused_rebuild().await;
    sink.pause(EventKind::SessionDestroyed);
    rex.send(1, session_destroyed(SESSION_ID));
    running
        .wait_until("queued destroy", |_| rex.received.load(Ordering::SeqCst) == 1)
        .await;
    rex.resume.notify_one();
    running
        .wait_until("unacknowledged destroy", |_| sink.count("destroyed") == 1)
        .await;
    (rex, sink, running)
}

#[tokio::test]
async fn round2_shutdown_interrupts_queued_catch_up() {
    let (_rex, sink, running) = paused_catch_up().await;
    running.stop().await.expect("stop");
    assert_eq!(sink.count("adapter.started"), 0);
}

#[tokio::test]
async fn round2_reconnect_interrupts_queued_catch_up() {
    let (rex, sink, running) = paused_catch_up().await;
    rex.reconnect(2);
    running.wait_live().await;
    assert_eq!(reset_reasons(&sink), ["adapter_start", "rex_reconnect"]);
    assert_eq!(sink.count("adapter.started"), 1);
    assert_eq!(running.projection.session_ids(), [SESSION_ID]);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_disconnect_invalidates_live_status_and_cached_pages_before_notification() {
    let rex = FakeRex::new();
    let running = start(rex.clone(), Arc::new(FakeSink::default()));
    running.wait_live().await;
    let first = running
        .projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("live snapshot");
    for generation in [0, 2] {
        rex.generation.store(generation, Ordering::SeqCst);
        let status = running.projection.status();
        assert_eq!(status.state, ProjectionState::Resyncing);
        assert_eq!(status.connection_generation, None);
        for snapshot_id in [None, Some(first.snapshot_id.clone())] {
            let request = SnapshotRequest {
                snapshot_id,
                ..SnapshotRequest::test_page()
            };
            assert_eq!(
                running.projection.snapshot(request).await,
                Err(ProjectionError::Unavailable)
            );
        }
    }
    rex.reconnect(2);
    running.wait_live().await;
    let status = running.projection.status();
    assert_eq!(status.connection_generation, Some(2));
    assert_ne!(status.state_epoch, first.state_epoch);
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_close_queued_during_started_ack_is_applied_before_live() {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    sink.pause(EventKind::AdapterStarted);
    let running = start(rex.clone(), sink.clone());
    running
        .wait_until("pending start", |_| sink.count("adapter.started") == 1)
        .await;
    sink.pause(EventKind::SessionDestroyed);
    rex.send(1, session_destroyed(SESSION_ID));
    running
        .wait_until("queued close", |_| rex.received.load(Ordering::SeqCst) == 1)
        .await;
    sink.release_ack.notify_one();
    running
        .wait_until("unacknowledged close", |_| sink.count("destroyed") == 1)
        .await;
    assert_ne!(running.projection.state(), ProjectionState::Live);
    assert_eq!(
        running.projection.snapshot(SnapshotRequest::test_page()).await,
        Err(ProjectionError::Unavailable)
    );
    sink.release_ack.notify_one();
    running.wait_live().await;
    assert!(running.projection.session_ids().is_empty());
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_baseline_floor_covers_events_queued_during_start_and_after_readiness() {
    let rex = FakeRex::new();
    rex.set_reply_seq(2);
    let sink = Arc::new(FakeSink::default());
    sink.pause(EventKind::AdapterStarted);
    let running = start(rex.clone(), sink.clone());
    running
        .wait_until("pending start", |_| sink.count("adapter.started") == 1)
        .await;
    rex.send(1, session_created(OTHER_SESSION_ID));
    running
        .wait_until("queued creation", |_| rex.received.load(Ordering::SeqCst) == 1)
        .await;
    sink.release_ack.notify_one();
    running.wait_live().await;
    rex.send(2, session_destroyed(OTHER_SESSION_ID));
    rex.send(3, session_destroyed(SESSION_ID));
    running
        .wait_until("post-baseline destroy", |p| p.session_ids().is_empty())
        .await;
    assert_eq!(sink.count("created"), 1, "only the baseline session was created");
    assert_eq!(sink.count("destroyed"), 1, "only the post-baseline close was published");
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round3_session_recovery_keeps_unaffected_snapshots_available() {
    let rex = FakeRex::new();
    rex.set_sessions(&[SESSION_ID, OTHER_SESSION_ID]);
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let epoch = running.projection.state_epoch();
    let request = |id: &str| SnapshotRequest {
        session: Some(SessionKey::new(key_part(id)).expect("session key")),
        ..SnapshotRequest::test_page()
    };
    let stale_page = running
        .projection
        .snapshot(request(SESSION_ID))
        .await
        .expect("first page");
    let fresh = Arc::new(AtomicBool::new(false));
    let available = fresh.clone();
    rex.set_handler(move |request| match request.method.as_str() {
        "session.view" if available.load(Ordering::SeqCst) => Ok(view_payload(SESSION_ID, 2)),
        "session.view" => Ok(view_payload(SESSION_ID, 1)),
        _ => Err(RexClientError::Timeout),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
    );
    running
        .wait_until("session resync", |_| sink.count("resync_required") == 1)
        .await;
    let cached = SnapshotRequest {
        snapshot_id: Some(stale_page.snapshot_id),
        ..request(SESSION_ID)
    };
    for snapshot in [SnapshotRequest::test_page(), request(SESSION_ID), cached] {
        assert_eq!(
            running.projection.snapshot(snapshot).await,
            Err(ProjectionError::Unavailable)
        );
    }
    let other = running
        .projection
        .snapshot(request(OTHER_SESSION_ID))
        .await
        .expect("unaffected snapshot");
    assert_eq!(other.state_epoch, epoch);
    fresh.store(true, Ordering::SeqCst);
    running
        .wait_until("replacement view", |p| p.session_revision(SESSION_ID) == Some(2))
        .await;
    let host = running
        .projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("host repaired");
    assert_eq!(host.state_epoch, epoch);
    assert_eq!(sink.count("adapter.started"), 1);
    running.stop().await.expect("stop");
}

async fn assert_pending_view_rebuilds(recovery_reply: fn() -> Result<Value, RexClientError>) {
    let rex = FakeRex::new();
    let sink = Arc::new(FakeSink::default());
    let running = start(rex.clone(), sink.clone());
    running.wait_live().await;
    let epoch = running.projection.state_epoch();

    let reads = Arc::new(AtomicU64::new(0));
    let session_reads = reads.clone();
    rex.set_handler(move |request| match request.method.as_str() {
        "session.view" if request.payload["session_id"] == SESSION_ID => {
            if session_reads.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(view_payload(SESSION_ID, 1))
            } else {
                recovery_reply()
            }
        }
        "session.list" => Ok(json!({"sessions": [{"session_id": OTHER_SESSION_ID, "label": "work"}]})),
        "session.view" => Ok(view_payload(OTHER_SESSION_ID, 1)),
        "session.list_blocks" => Ok(json!({"blocks": []})),
        _ => Ok(json!({})),
    });
    rex.send(
        1,
        session_event(SESSION_ID, "session_view_changed", json!({"revision": 2})),
    );
    running
        .wait_until("a fresh baseline after the failed session repair", |projection| {
            projection.state() == ProjectionState::Live && projection.state_epoch() != epoch
        })
        .await;
    assert_eq!(reads.load(Ordering::SeqCst), 2, "initial enrichment and one repair");
    assert_eq!(sink.count("resync_required"), 1);
    assert_eq!(sink.count("destroyed"), 0);
    assert_eq!(reset_reasons(&sink), ["adapter_start", "rex_event_gap"]);
    assert_eq!(running.projection.session_ids(), [OTHER_SESSION_ID]);
    let host = running
        .projection
        .snapshot(SnapshotRequest::test_page())
        .await
        .expect("the missing session no longer blocks host snapshots");
    assert_eq!(host.state_epoch, running.projection.state_epoch());
    running.stop().await.expect("stop");
}

#[tokio::test]
async fn round4_pending_view_rebuilds_when_session_disappears_without_a_destroy_event() {
    assert_pending_view_rebuilds(|| Err(not_found())).await;
}

#[tokio::test]
async fn round4_pending_view_rebuilds_on_malformed_reply() {
    assert_pending_view_rebuilds(|| Ok(json!({}))).await;
}

#[tokio::test]
async fn round4_pending_view_rebuilds_on_failed_read() {
    assert_pending_view_rebuilds(|| Err(RexClientError::Timeout)).await;
}
