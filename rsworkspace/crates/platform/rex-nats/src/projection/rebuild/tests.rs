use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::Message;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::FixedEpochClock;
use trogonai_proto::rex::v1::{
    BlockSummary, EventEnvelope, HostSnapshot, Principal, ProgramStatusRecord, SessionCreated, SessionView,
    event_envelope,
};

use super::*;
use crate::event_sink::{EventSinkError, JetStreamEventSink, PublishReceipt};
use crate::events::{EventContext, EventNormalizer};
use crate::projection::{Projection, SnapshotPage, SnapshotRequest, StateEpoch};
use crate::subjects::{EventKind, EventSubject, EventTarget, HostAlias, SessionKey};

const SESSION_ID: &str = "session:8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const SESSION_KEY: &str = "8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01";
const OTHER_SESSION_ID: &str = "session:11111111-2222-3333-4444-555555555555";
const OTHER_SESSION_KEY: &str = "11111111-2222-3333-4444-555555555555";

#[derive(Clone, Default)]
struct FakeSinkState {
    events: Vec<NormalizedEvent>,
    next_sequence: u64,
}

#[derive(Clone, Default)]
struct FakeSink {
    state: Arc<Mutex<FakeSinkState>>,
    fail: Arc<AtomicBool>,
}

impl FakeSink {
    fn events(&self) -> Vec<NormalizedEvent> {
        self.state.lock().expect("sink").events.clone()
    }
}

#[async_trait::async_trait]
impl EventSink for FakeSink {
    async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, EventSinkError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(EventSinkError::Publish("simulated".to_owned()));
        }
        let mut state = self.state.lock().expect("sink");
        state.next_sequence += 1;
        let sequence = state.next_sequence;
        state.events.push(event);
        Ok(PublishReceipt {
            stream_sequence: sequence,
            duplicate: false,
        })
    }
}

#[derive(Clone)]
struct FakeStateSource {
    state: RexState,
}

#[async_trait::async_trait]
impl StateSource for FakeStateSource {
    async fn read_state(&self) -> Result<RexState, StateSourceError> {
        Ok(self.state.clone())
    }
}

fn context() -> EventContext {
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
    }
}

fn normalizer() -> EventNormalizer<FixedEpochClock> {
    EventNormalizer::new(context(), FixedEpochClock::from_secs(1_700_000_000))
}

fn view() -> SessionView {
    SessionView {
        session_id: Some(SESSION_ID.to_owned()),
        display_name: Some("work".to_owned()),
        revision: Some(3),
        active_window_id: None,
        windows: Vec::new(),
    }
}

fn state(sessions: Vec<RexSessionState>) -> RexState {
    RexState {
        connection: RexConnection {
            host_id: "rex-host-a".to_owned(),
            rex_instance_id: "instance-1".to_owned(),
            api_revision: 31,
            max_message_bytes: 1_048_576,
        },
        rex_version: "1.0.1".to_owned(),
        api_revision: 31,
        sessions,
        snapshot_seq: 10,
    }
}

fn session_state() -> RexSessionState {
    RexSessionState {
        session_id: SESSION_ID.to_owned(),
        display_name: "work".to_owned(),
        view: Some(view()),
        blocks: vec![RexBlockState {
            block: BlockSummary {
                block_id: Some("block:018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3".to_owned()),
                session_id: Some(SESSION_ID.to_owned()),
                window_id: Some("window:3173db30-c5f2-4c89-b344-d9a4fd7db621".to_owned()),
                display_name: Some("shell".to_owned()),
                creator_name: Some("com.superlogical.terminal".to_owned()),
                ..BlockSummary::default()
            },
            cwd: Some("file:///tmp/project".to_owned()),
            cwd_reporter: None,
            last_exit: None,
            program_status: vec![ProgramStatusRecord {
                record_id: Some(String::new()),
                root: Some(true),
                state: Some("working".to_owned()),
                title: Some("root".to_owned()),
                ..ProgramStatusRecord::default()
            }],
        }],
    }
}

fn pipeline(sink: Arc<FakeSink>) -> (EventPipeline<FakeSink, FixedEpochClock>, Arc<InMemoryProjection>) {
    let projection = Arc::new(InMemoryProjection::new(
        StateEpoch::new("epoch-0").expect("epoch"),
        "instance-1",
    ));
    (
        EventPipeline::new(sink, projection.clone(), normalizer(), "adapter-1"),
        projection,
    )
}

fn session_created_event(session_id: &str, session_key: &str, display_name: &str) -> NormalizedEvent {
    let subject = EventSubject::new(
        HostAlias::new("host-a").expect("host"),
        EventTarget::Session(SessionKey::new(session_key).expect("session key")),
        EventKind::SessionCreated,
    )
    .expect("subject");
    let envelope = EventEnvelope {
        event_id: Some(format!("evt-created-{session_key}")),
        event_type: Some("created".to_owned()),
        state_epoch: Some("epoch-1".to_owned()),
        data: Some(event_envelope::Data::SessionCreated(Box::new(SessionCreated {
            session_id: Some(session_id.to_owned()),
            display_name: Some(display_name.to_owned()),
        }))),
        ..EventEnvelope::default()
    };
    NormalizedEvent::new(subject, envelope).expect("event")
}

async fn host_snapshot(projection: &InMemoryProjection) -> (HostSnapshot, SnapshotPage) {
    let page = projection
        .snapshot(SnapshotRequest::first_page())
        .await
        .expect("snapshot");
    let mut payload = page.payload.clone();
    let snapshot = HostSnapshot::decode(&mut payload).expect("decode");
    (snapshot, page)
}

#[tokio::test]
async fn rebuild_publishes_reset_baseline_and_started_in_one_epoch() {
    let sink = Arc::new(FakeSink::default());
    let (pipeline, projection) = pipeline(sink.clone());
    let source = FakeStateSource {
        state: state(vec![session_state()]),
    };
    let previous_epoch = projection.state_epoch();

    let outcome = pipeline
        .rebuild(RebuildReason::AdapterStart, &source)
        .await
        .expect("rebuild");

    assert_ne!(outcome.state_epoch, previous_epoch);
    assert_eq!(projection.state(), ProjectionState::Live);
    assert_eq!(outcome.sessions, 1);
    assert_eq!(projection.host_revision(), outcome.host_revision);
    assert!(outcome.host_revision.get() > 0);

    let events = sink.events();
    assert_eq!(
        events.first().map(|event| event.subject.event()),
        Some(EventKind::AdapterStateReset)
    );
    assert_eq!(
        events.last().map(|event| event.subject.event()),
        Some(EventKind::AdapterStarted)
    );
    assert!(
        events
            .iter()
            .any(|event| event.subject.event() == EventKind::SessionCreated)
    );
    assert!(
        events
            .iter()
            .any(|event| event.subject.event() == EventKind::SessionViewChanged)
    );
    assert!(
        events
            .iter()
            .any(|event| event.subject.event() == EventKind::BlockCreated)
    );
    assert!(
        events
            .iter()
            .any(|event| event.subject.event() == EventKind::BlockCwdChanged)
    );
    assert!(
        events
            .iter()
            .any(|event| event.subject.event() == EventKind::ProgramStatusChanged)
    );
    for event in &events {
        assert_eq!(
            event.envelope.state_epoch.as_deref(),
            Some(outcome.state_epoch.as_str())
        );
    }

    let (snapshot, page) = host_snapshot(&projection).await;
    assert_eq!(page.host_revision, outcome.host_revision);
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(snapshot.sessions[0].session_id.as_deref(), Some(SESSION_ID));
    assert_eq!(snapshot.sessions[0].blocks.len(), 1);
    assert_eq!(snapshot.sessions[0].blocks[0].program_status.len(), 1);
}

#[tokio::test]
async fn reconnect_rereads_state_and_starts_a_new_epoch() {
    let sink = Arc::new(FakeSink::default());
    let (pipeline, projection) = pipeline(sink.clone());
    let first = pipeline
        .rebuild(
            RebuildReason::AdapterStart,
            &FakeStateSource {
                state: state(vec![session_state()]),
            },
        )
        .await
        .expect("first");

    let second = pipeline
        .rebuild(
            RebuildReason::RexReconnect,
            &FakeStateSource {
                state: state(vec![RexSessionState {
                    session_id: OTHER_SESSION_ID.to_owned(),
                    display_name: "other".to_owned(),
                    view: None,
                    blocks: Vec::new(),
                }]),
            },
        )
        .await
        .expect("second");

    assert_ne!(first.state_epoch, second.state_epoch);
    let published = sink.events();
    for kind in [EventKind::AdapterStateReset, EventKind::AdapterStarted] {
        let ids: Vec<_> = published
            .iter()
            .filter(|event| event.subject.event() == kind)
            .map(NormalizedEvent::event_id)
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1], "JetStream must not deduplicate separate epochs");
    }
    assert_eq!(projection.state(), ProjectionState::Live);
    assert_eq!(projection.session_ids(), vec![OTHER_SESSION_ID.to_owned()]);
    let events = sink.events();
    assert!(
        events
            .iter()
            .filter(|event| event.subject.event() == EventKind::AdapterStateReset)
            .count()
            >= 2
    );
    assert!(
        events
            .iter()
            .filter(|event| event.envelope.state_epoch.as_deref() == Some(second.state_epoch.as_str()))
            .any(|event| event.subject.event() == EventKind::SessionCreated)
    );
}

#[tokio::test]
async fn publish_failure_marks_the_projection_resyncing() {
    let sink = Arc::new(FakeSink::default());
    let (pipeline, projection) = pipeline(sink.clone());
    sink.fail.store(true, Ordering::SeqCst);

    let error = pipeline
        .rebuild(
            RebuildReason::AdapterStart,
            &FakeStateSource {
                state: state(vec![session_state()]),
            },
        )
        .await
        .expect_err("rebuild must fail");

    assert!(matches!(error, PipelineError::Sink(EventSinkError::Publish(_))));
    assert_eq!(projection.state(), ProjectionState::Resyncing);
}

struct GatedSink<S> {
    inner: S,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl<S> EventSink for GatedSink<S>
where
    S: EventSink,
{
    async fn publish(&self, event: NormalizedEvent) -> Result<PublishReceipt, EventSinkError> {
        let receipt = self.inner.publish(event).await?;
        self.entered.notify_one();
        self.release.notified().await;
        Ok(receipt)
    }
}

fn jetstream_pipeline(
    sink: JetStreamEventSink<NatsJetStreamClient>,
) -> (
    EventPipeline<JetStreamEventSink<NatsJetStreamClient>, FixedEpochClock>,
    Arc<InMemoryProjection>,
) {
    let projection = Arc::new(InMemoryProjection::new(
        StateEpoch::new("epoch-0").expect("epoch"),
        "instance-1",
    ));
    (
        EventPipeline::new(Arc::new(sink), projection.clone(), normalizer(), "adapter-1"),
        projection,
    )
}

async fn jetstream_sink(server: &JetStreamTestServer) -> JetStreamEventSink<NatsJetStreamClient> {
    let jetstream = server.jetstream().await;
    let mut config = crate::event_sink::expected_stream_config();
    config.num_replicas = 1;
    jetstream.create_stream(config).await.expect("create stream");
    JetStreamEventSink::new(NatsJetStreamClient::new(jetstream), Duration::from_secs(5))
}

#[tokio::test]
async fn jetstream_ack_precedes_projection_visibility() {
    let server = JetStreamTestServer::start().await;
    let sink = jetstream_sink(&server).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let gated = GatedSink {
        inner: sink,
        entered: entered.clone(),
        release: release.clone(),
    };
    let projection = Arc::new(InMemoryProjection::new(
        StateEpoch::new("epoch-0").expect("epoch"),
        "instance-1",
    ));
    projection.set_live();
    let publisher = {
        let pipeline = EventPipeline::new(Arc::new(gated), projection.clone(), normalizer(), "adapter-1");
        tokio::spawn(async move {
            pipeline
                .publish(session_created_event(SESSION_ID, SESSION_KEY, "work"))
                .await
        })
    };

    entered.notified().await;
    assert_eq!(
        projection.host_revision(),
        HostRevision::ZERO,
        "the projection must not show an event before the sink's ack future resolves"
    );
    release.notify_one();
    let receipt = publisher.await.expect("join").expect("publish");

    assert_eq!(projection.host_revision(), HostRevision::new(receipt.stream_sequence));
    let (snapshot, page) = host_snapshot(&projection).await;
    assert_eq!(page.host_revision.get(), receipt.stream_sequence);
    assert_eq!(snapshot.sessions.len(), 1);
}

#[tokio::test]
async fn snapshots_stitch_to_concurrent_events() {
    fn session_ids(snapshot: &HostSnapshot) -> Vec<&str> {
        let mut ids: Vec<_> = snapshot
            .sessions
            .iter()
            .map(|session| session.session_id.as_deref().expect("session id"))
            .collect();
        ids.sort_unstable();
        ids
    }

    let server = JetStreamTestServer::start().await;
    let sink = jetstream_sink(&server).await;
    let (pipeline, projection) = jetstream_pipeline(sink);
    let pipeline = Arc::new(pipeline);
    pipeline
        .rebuild(
            RebuildReason::AdapterStart,
            &FakeStateSource {
                state: state(vec![session_state()]),
            },
        )
        .await
        .expect("baseline");
    let (before, before_page) = host_snapshot(&projection).await;
    assert_eq!(session_ids(&before), [SESSION_ID]);

    let publisher = {
        let pipeline = pipeline.clone();
        tokio::spawn(async move {
            pipeline
                .publish(session_created_event(OTHER_SESSION_ID, OTHER_SESSION_KEY, "other"))
                .await
                .expect("publish")
        })
    };
    let (during, during_page) = host_snapshot(&projection).await;
    let receipt = publisher.await.expect("join");
    let (after, after_page) = host_snapshot(&projection).await;

    assert!(receipt.stream_sequence > before_page.host_revision.get());
    if during_page.host_revision == before_page.host_revision {
        assert_eq!(session_ids(&during), [SESSION_ID]);
    } else {
        assert_eq!(during_page.host_revision.get(), receipt.stream_sequence);
        assert_eq!(session_ids(&during), [OTHER_SESSION_ID, SESSION_ID]);
    }
    assert_eq!(after_page.host_revision.get(), receipt.stream_sequence);
    assert_eq!(session_ids(&after), [OTHER_SESSION_ID, SESSION_ID]);
}

#[tokio::test]
async fn baseline_events_cover_program_status_records() {
    let sink = Arc::new(FakeSink::default());
    let (pipeline, _projection) = pipeline(sink.clone());
    pipeline
        .rebuild(
            RebuildReason::AdapterStart,
            &FakeStateSource {
                state: state(vec![session_state()]),
            },
        )
        .await
        .expect("rebuild");

    let events = sink.events();
    let status = events
        .iter()
        .find(|event| event.subject.event() == EventKind::ProgramStatusChanged)
        .expect("status baseline");
    match &status.envelope.data {
        Some(event_envelope::Data::ProgramStatusChanged(changed)) => {
            let record = changed.record.as_option().expect("record");
            assert_eq!(record.root, Some(true));
            assert_eq!(record.state.as_deref(), Some("working"));
        }
        other => panic!("unexpected data: {other:?}"),
    }
}

#[tokio::test]
async fn round3_baseline_keeps_both_program_status_scopes_with_the_same_id() {
    let sink = Arc::new(FakeSink::default());
    let (pipeline, projection) = pipeline(sink.clone());
    let mut session = session_state();
    session.blocks[0].program_status = [false, true]
        .into_iter()
        .map(|root| {
            let wire =
                serde_json::from_value(serde_json::json!({"root": root, "id": "shared"})).expect("program status");
            program_status_record("shared", wire, Default::default())
        })
        .collect();
    pipeline
        .rebuild(
            RebuildReason::AdapterStart,
            &FakeStateSource {
                state: state(vec![session]),
            },
        )
        .await
        .expect("rebuild");
    let events = sink.events();
    let ids: Vec<_> = events
        .iter()
        .filter(|event| event.subject.event() == EventKind::ProgramStatusChanged)
        .map(NormalizedEvent::event_id)
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1], "the broker must retain both status records");
    let (snapshot, _) = host_snapshot(&projection).await;
    let records = &snapshot.sessions[0].blocks[0].program_status;
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .all(|record| record.record_id.as_deref() == Some("shared"))
    );
    assert_ne!(records[0].root, records[1].root);
}
