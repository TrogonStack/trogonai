//! End-to-end execution tests against the scheduler schedules WASM bundle.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use buffa::Message as _;
use buffa::MessageField;
use buffa::MessageName as _;
use support::{ContendedEventStore, InMemoryEventStore, InMemorySnapshotStore};
use trogon_decider_runtime::{
    AdmissionLimit, AppendStreamRequest, AuthorizationDeniedError, CommandAdmission, CommandAuthorizer, CommandId,
    CommandPrincipal, ConcurrencyAdmission, ConflictRetryLimit, DeciderRuntime, DiscardAndReplaySnapshotFailure, Event,
    EventId, Headers, ImmediateSnapshotTaskScheduler, PreconditionConflictError, PrincipalClaim, PrincipalId,
    PrincipalKind, ReadFrom, ReplayChunkSize, ReplayLimit, SnapshotCadence, SnapshotFailure, SnapshotFailureDecision,
    StreamAppend, StreamPosition, StreamWritePrecondition, UnauthorizedError,
};
use trogon_decider_wasm_runtime::{
    EvolveError, OpaqueSnapshotPayload, SnapshotRestoreError, Wasm, WasmCommandError, WasmDeciderEngine,
    WasmDeciderModule, WasmEngineConfig, WasmSnapshotFailureContext, WasmSnapshotFailurePolicy, WasmSnapshotId,
    WithSnapshotStore,
};
use trogon_decider_wit::host::CommandEnvelope;
use trogonai_base_proto::trogon::content::v1alpha1 as content_v1alpha1;
use trogonai_scheduler_proto::{CREATE_SCHEDULE_TYPE_URL, PAUSE_SCHEDULE_TYPE_URL, RESUME_SCHEDULE_TYPE_URL, v1};

const SCHEDULE_ID: &str = "0198be07a38479e1a376f250f9181be9";
const MISSING_SCHEDULE_ID: &str = "0198be07a38479e1a376f250f9181bea";

fn schedules_wasm() -> Vec<u8> {
    let relative = "../../../target/components/decider/trogon_schedules_decider.wasm";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "run `mise run artifacts:wasm-components` to build trogon_schedules_decider.wasm (expected {}): {error}",
            path.display()
        )
    })
}

/// The fixture compiled once for the whole test process.
///
/// Compiling the component costs more than everything else a test here does,
/// and Cranelift runs unoptimized in debug and coverage builds, so compiling it
/// per test pushed this binary past its timeout. A clone shares the engine and
/// the pre-instantiated component, the way production shares one engine per
/// process; every execution still gets its own store and guest instance.
fn schedules_module() -> WasmDeciderModule {
    static MODULE: OnceLock<WasmDeciderModule> = OnceLock::new();
    MODULE
        .get_or_init(|| {
            let engine = WasmDeciderEngine::new(WasmEngineConfig::default()).expect("engine builds");
            WasmDeciderModule::load(engine, &schedules_wasm()).expect("module loads")
        })
        .clone()
}

/// Commands name a schedule by its object id. Streams and snapshots use the bare UUID.
fn object_id(id: &str) -> String {
    format!("sch_{}", uuid::Uuid::parse_str(id).expect("schedule ids are uuids"))
}

fn create_command(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: CREATE_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::CreateSchedule {
            schedule_id: object_id(id),
            status: MessageField::some(v1::ScheduleStatus {
                kind: Some(v1::schedule_status::Scheduled {}.into()),
            }),
            schedule: MessageField::some(v1::Schedule {
                catchup_window: Default::default(),
                kind: Some(
                    v1::schedule::Every {
                        every: MessageField::some(buffa_types::google::protobuf::Duration {
                            seconds: 30,
                            nanos: 0,
                            ..buffa_types::google::protobuf::Duration::default()
                        }),
                        starts_at: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            delivery: MessageField::some(v1::Delivery {
                kind: Some(
                    v1::delivery::NatsMessage {
                        subject: "agent.run".to_string(),
                        ttl: MessageField::none(),
                        source: MessageField::none(),
                    }
                    .into(),
                ),
            }),
            message: MessageField::some(v1::Message {
                content: MessageField::some(content_v1alpha1::Content {
                    content_type: "application/json".to_string(),
                    data: br#"{"kind":"heartbeat"}"#.to_vec(),
                }),
                headers: Vec::new(),
            }),
        }
        .encode_to_vec(),
    }
}

fn pause_command(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: PAUSE_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::PauseSchedule {
            schedule_id: object_id(id),
        }
        .encode_to_vec(),
    }
}

fn resume_command(id: &str) -> CommandEnvelope {
    CommandEnvelope {
        type_: RESUME_SCHEDULE_TYPE_URL.to_string(),
        payload: v1::ResumeSchedule {
            schedule_id: object_id(id),
        }
        .encode_to_vec(),
    }
}

fn unknown_command() -> CommandEnvelope {
    CommandEnvelope {
        type_: "type.googleapis.com/trogonai.scheduler.schedules.v1.DoesNotExist".to_string(),
        payload: Vec::new(),
    }
}

fn position(value: u64) -> StreamPosition {
    StreamPosition::try_new(value).expect("test stream position must be non-zero")
}

fn replay_limit(value: u64) -> ReplayLimit {
    ReplayLimit::try_new(value).expect("test replay limit must be non-zero")
}

fn chunk_size(value: u64) -> ReplayChunkSize {
    ReplayChunkSize::try_new(value).expect("test chunk size must be non-zero")
}

#[tokio::test]
async fn create_takes_the_no_stream_fast_path() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    assert_eq!(result.stream_position, position(1));
    assert_eq!(result.events.len(), 1);
    assert_eq!(result.events[0].r#type, v1::ScheduleCreated::FULL_NAME);
    assert_eq!(event_store.read_stream_calls(), 0);
    assert_eq!(
        event_store.write_preconditions(),
        vec![StreamWritePrecondition::NoStream]
    );
    assert_eq!(
        event_store.stored_event_types(SCHEDULE_ID),
        vec![v1::ScheduleCreated::FULL_NAME.to_string()]
    );
}

#[tokio::test]
async fn a_descriptor_no_stream_precondition_skips_the_replay_read() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    assert_eq!(event_store.read_stream_calls(), 0);
    assert_eq!(
        event_store.write_preconditions(),
        vec![StreamWritePrecondition::NoStream]
    );
}

#[tokio::test]
async fn an_expected_revision_conflicts_with_a_descriptor_no_stream_precondition() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .with_expected_revision(position(1))
        .await
    else {
        panic!("expected a precondition conflict");
    };

    assert!(
        matches!(
            error,
            WasmCommandError::PreconditionConflict(PreconditionConflictError::CreateWithRevision)
        ),
        "{error}"
    );
    assert_eq!(event_store.read_stream_calls(), 0);
    assert!(event_store.write_preconditions().is_empty());
}

#[tokio::test]
async fn an_expected_revision_conflicting_with_a_create_skips_snapshot_and_stream_reads() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .execute(&create_command(SCHEDULE_ID))
        .with_expected_revision(position(1))
        .await
    else {
        panic!("expected a precondition conflict");
    };

    assert!(
        matches!(
            error,
            WasmCommandError::PreconditionConflict(PreconditionConflictError::CreateWithRevision)
        ),
        "{error}"
    );
    assert_eq!(snapshot_store.read_snapshot_calls(), 0);
    assert_eq!(event_store.read_stream_calls(), 0);
}

#[tokio::test]
async fn pause_replays_history_and_appends_at_observed_position() {
    let module = schedules_module();
    let runtime = DeciderRuntime::new(InMemoryEventStore::default(), Wasm::new(module));

    runtime
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    let result = runtime.execute(&pause_command(SCHEDULE_ID)).observed().await;
    assert_eq!(result.observed, Some(position(1)));
    let result = result.result.expect("pause succeeds");

    assert_eq!(result.stream_position, position(2));
    assert_eq!(result.events.len(), 1);
    assert_eq!(runtime.store().reads_from(), vec![ReadFrom::Beginning]);
    assert_eq!(
        runtime.store().write_preconditions(),
        vec![
            StreamWritePrecondition::NoStream,
            StreamWritePrecondition::At(position(1))
        ]
    );
}

#[tokio::test]
async fn pausing_a_missing_schedule_is_rejected() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(MISSING_SCHEDULE_ID))
        .await
    else {
        panic!("expected rejection");
    };

    assert!(matches!(error, WasmCommandError::Rejected(_)), "{error}");
    assert_eq!(event_store.write_preconditions(), Vec::new());
}

#[tokio::test]
async fn an_unknown_command_type_fails_at_stream_id_resolution() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&unknown_command())
        .await
    else {
        panic!("expected stream id resolution failure");
    };

    let WasmCommandError::StreamId(detail) = error else {
        panic!("expected stream id error, got {error}");
    };
    assert_eq!(detail.code, "invalid-command");
    assert_eq!(event_store.read_stream_calls(), 0);
}

#[tokio::test]
async fn changing_host_cadence_preserves_events_and_guest_state() {
    let module = schedules_module();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    let create_id = CommandId::new(uuid::Uuid::from_u128(1));
    let pause_id = CommandId::new(uuid::Uuid::from_u128(2));
    let run = async |cadence| {
        let events = InMemoryEventStore::default();
        let snapshots = InMemorySnapshotStore::default();
        let runtime = DeciderRuntime::new(&events, Wasm::new(&module)).with_snapshot(WithSnapshotStore::new(
            &snapshots,
            &ImmediateSnapshotTaskScheduler,
            cadence,
        ));
        for (command, command_id) in [
            (create_command(SCHEDULE_ID), create_id),
            (pause_command(SCHEDULE_ID), pause_id),
        ] {
            runtime.execute(&command).with_command_id(command_id).await.unwrap();
        }
        let snapshot = snapshots.get(id.as_str()).unwrap();
        assert_eq!(snapshot.position, position(2));
        (events.reads_from(), events.stored_events(SCHEDULE_ID), snapshot)
    };

    let (resumed, resumed_events, resumed_state) = run(SnapshotCadence::every_events(1)).await;
    let (replayed, replayed_events, replayed_state) = run(SnapshotCadence::every_events(2)).await;
    assert_eq!(resumed, [ReadFrom::after(position(1)).unwrap()]);
    assert_eq!(replayed, [ReadFrom::Beginning]);
    assert_eq!(resumed_events, replayed_events);
    assert_eq!(resumed_state, replayed_state);
}

#[tokio::test]
async fn disabled_snapshot_writes_allow_resuming_from_an_existing_snapshot() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    let snapshot = snapshot_store
        .get(snapshot_id.as_str())
        .expect("create must write a snapshot");
    assert_eq!(snapshot.position, position(1));

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause resumed from the snapshot must be accepted");

    assert_eq!(result.stream_position, position(2));
    let expected_resume = ReadFrom::after(position(1)).expect("resume position advances");
    assert_eq!(event_store.reads_from(), vec![expected_resume]);
    assert_eq!(snapshot_store.get(snapshot_id.as_str()), Some(snapshot));
}

#[tokio::test]
async fn invalid_snapshot_at_the_stream_head_is_a_typed_failure_before_append() {
    let module = schedules_module();
    let events = InMemoryEventStore::default();
    let snapshots = InMemorySnapshotStore::default();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .unwrap();
    snapshots.insert(
        id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(1), OpaqueSnapshotPayload::new(Vec::new())),
    );

    let result = DeciderRuntime::new(&events, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshots,
            &ImmediateSnapshotTaskScheduler,
            SnapshotCadence::Never,
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await;
    let Err(WasmCommandError::InvalidSnapshot(SnapshotRestoreError::DecodeFailed(error))) = result else {
        panic!("expected the guest's snapshot error, got {result:?}");
    };
    assert_eq!(
        error.details,
        [("cause.0".to_string(), "missing schema_version".to_string())]
    );
    assert_eq!(events.stored_events(SCHEDULE_ID).len(), 1);
    assert_eq!(snapshots.get(id.as_str()).unwrap().position, position(1));
}

#[tokio::test]
async fn a_snapshot_policy_can_recover_decode_failures_and_refuse_invalid_state() {
    struct ReplayUnreadable;

    impl<E> WasmSnapshotFailurePolicy<E> for ReplayUnreadable {
        fn decide_snapshot_failure(&self, context: WasmSnapshotFailureContext<'_, E>) -> SnapshotFailureDecision {
            match context.failure {
                SnapshotFailure::InvalidSnapshot(SnapshotRestoreError::DecodeFailed(_)) => {
                    SnapshotFailureDecision::DiscardAndReplay
                }
                _ => SnapshotFailureDecision::Fail,
            }
        }
    }

    let module = schedules_module();
    let events = InMemoryEventStore::default();
    let snapshots = InMemorySnapshotStore::default();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    DeciderRuntime::new(&events, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshots,
            &ImmediateSnapshotTaskScheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .unwrap();

    let pause = pause_command(SCHEDULE_ID);
    let attempt = || {
        DeciderRuntime::new(&events, Wasm::new(&module)).with_snapshot(
            WithSnapshotStore::new(&snapshots, &ImmediateSnapshotTaskScheduler, SnapshotCadence::Never)
                .with_snapshot_failure_policy(ReplayUnreadable),
        )
    };
    let mut frame = snapshots.get(id.as_str()).unwrap().payload.into_bytes();
    // Protobuf keeps the last value of field 2. An empty payload decodes to a state without a lifecycle.
    frame.extend_from_slice(b"\x12\x00");
    snapshots.insert(
        id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(1), OpaqueSnapshotPayload::new(frame)),
    );
    let result = attempt().execute(&pause).await;
    let Err(WasmCommandError::InvalidSnapshot(SnapshotRestoreError::InvalidState(error))) = result else {
        panic!("expected invalid snapshot state, got {result:?}");
    };
    assert_eq!(error.details[0].1, "state value is missing");
    assert_eq!(events.stored_events(SCHEDULE_ID).len(), 1);

    snapshots.insert(
        id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(1), OpaqueSnapshotPayload::new(Vec::new())),
    );
    assert_eq!(attempt().execute(&pause).await.unwrap().stream_position, position(2));
}

#[tokio::test]
async fn replay_distinguishes_undecodable_events_from_invalid_transitions() {
    async fn replay_creation(content: Vec<u8>) -> EvolveError {
        let module = schedules_module();
        let events = InMemoryEventStore::default();
        events
            .append_stream(AppendStreamRequest {
                stream_id: SCHEDULE_ID,
                stream_write_precondition: StreamWritePrecondition::NoStream,
                events: vec![Event {
                    id: EventId::new(uuid::Uuid::now_v7()),
                    r#type: v1::ScheduleCreated::FULL_NAME.to_owned(),
                    content,
                    headers: Headers::default(),
                }],
            })
            .await
            .unwrap();
        let result = DeciderRuntime::new(&events, Wasm::new(&module))
            .execute(&pause_command(SCHEDULE_ID))
            .await;
        assert_eq!(events.stored_events(SCHEDULE_ID).len(), 1);
        let Err(WasmCommandError::Evolve(error)) = result else {
            panic!("expected replay failure, got {result:?}");
        };
        error
    }

    let malformed = replay_creation(vec![0xff]).await;
    assert!(matches!(malformed, EvolveError::DecodeFailed(_)));
    let missing_schedule = replay_creation(v1::ScheduleCreated::default().encode_to_vec()).await;
    assert!(matches!(missing_schedule, EvolveError::InvalidTransition(_)));
}

#[tokio::test]
async fn invalid_snapshot_recovery_replays_the_whole_stream_and_repairs_after_append() {
    let module = schedules_module();
    let events = InMemoryEventStore::default();
    let snapshots = InMemorySnapshotStore::default();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .unwrap();
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .unwrap();
    snapshots.insert(
        id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(1), OpaqueSnapshotPayload::new(Vec::new())),
    );

    let recovered = DeciderRuntime::new(&events, Wasm::new(&module))
        .with_snapshot(
            WithSnapshotStore::new(
                &snapshots,
                &ImmediateSnapshotTaskScheduler,
                SnapshotCadence::every_events(100),
            )
            .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
        )
        .with_replay_chunk_size(chunk_size(1))
        .execute(&resume_command(SCHEDULE_ID))
        .await
        .unwrap();
    assert_eq!(recovered.stream_position, position(3));
    assert_eq!(snapshots.read_snapshot_calls(), 1);
    assert_eq!(
        events.reads_from(),
        vec![
            ReadFrom::Beginning,
            ReadFrom::after(position(1)).unwrap(),
            ReadFrom::Beginning,
            ReadFrom::after(position(1)).unwrap()
        ]
    );
    assert_eq!(snapshots.get(id.as_str()).unwrap().position, position(3));

    DeciderRuntime::new(&events, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshots,
            &ImmediateSnapshotTaskScheduler,
            SnapshotCadence::Never,
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("the repaired snapshot restores without recovery");
    assert_eq!(events.reads_from().last(), Some(&ReadFrom::after(position(3)).unwrap()));
}

#[tokio::test]
async fn snapshot_repair_requires_a_successful_append_and_enabled_writes() {
    let module = schedules_module();
    let events = ContendedEventStore::default();
    let snapshots = InMemorySnapshotStore::default();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .unwrap();
    let damaged = trogon_decider_runtime::Snapshot::new(position(1), OpaqueSnapshotPayload::new(Vec::new()));
    snapshots.insert(id.as_str(), damaged.clone());
    let recover = async |command: CommandEnvelope, cadence| {
        DeciderRuntime::new(&events, Wasm::new(&module))
            .with_snapshot(
                WithSnapshotStore::new(&snapshots, &ImmediateSnapshotTaskScheduler, cadence)
                    .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
            )
            .execute(&command)
            .await
    };

    let enabled = SnapshotCadence::every_events(100);
    let rejected = recover(resume_command(SCHEDULE_ID), enabled).await;
    assert!(matches!(rejected, Err(WasmCommandError::Rejected(_))));
    assert_eq!(snapshots.get(id.as_str()).unwrap(), damaged);

    events.contend(1);
    let failed = recover(pause_command(SCHEDULE_ID), enabled).await;
    assert!(matches!(failed, Err(WasmCommandError::Append(_))));
    assert_eq!(snapshots.get(id.as_str()).unwrap(), damaged);

    let success = recover(pause_command(SCHEDULE_ID), SnapshotCadence::Never)
        .await
        .unwrap();
    assert_eq!(success.stream_position, position(2));
    assert_eq!(snapshots.read_snapshot_calls(), 3);
    assert_eq!(snapshots.get(id.as_str()).unwrap(), damaged);
}

#[tokio::test]
async fn invalid_snapshot_recovery_still_obeys_the_replay_limit() {
    let module = schedules_module();
    let events = InMemoryEventStore::default();
    let snapshots = InMemorySnapshotStore::default();
    let id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .unwrap();
    DeciderRuntime::new(&events, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .unwrap();
    snapshots.insert(
        id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(2), OpaqueSnapshotPayload::new(Vec::new())),
    );

    let result = DeciderRuntime::new(&events, Wasm::new(&module))
        .with_snapshot(
            WithSnapshotStore::new(&snapshots, &ImmediateSnapshotTaskScheduler, SnapshotCadence::Never)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
        )
        .with_replay_limit(replay_limit(1))
        .execute(&resume_command(SCHEDULE_ID))
        .await;
    assert!(matches!(result, Err(WasmCommandError::ReplayLimitExceeded(_))));
    assert_eq!(events.stored_events(SCHEDULE_ID).len(), 2);
    assert!(snapshots.get(id.as_str()).unwrap().payload.as_bytes().is_empty());
}

#[tokio::test]
async fn a_snapshot_ahead_of_the_stream_is_rejected() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    snapshot_store.insert(
        snapshot_id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(5), OpaqueSnapshotPayload::new(Vec::new())),
    );

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected snapshot ahead of stream error");
    };

    assert!(matches!(error, WasmCommandError::SnapshotAheadOfStream(_)), "{error}");
}

#[tokio::test]
async fn a_snapshot_read_failure_is_rejected_by_default() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    snapshot_store.fail_reads();

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected snapshot read failure");
    };

    assert!(matches!(error, WasmCommandError::ReadSnapshot(_)), "{error}");
    assert_eq!(event_store.read_stream_calls(), 0);
}

#[tokio::test]
async fn discard_and_replay_recovers_from_a_snapshot_read_failure() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    snapshot_store.fail_reads();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(
            WithSnapshotStore::new(&snapshot_store, &scheduler, SnapshotCadence::every_events(1))
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
        )
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("discard-and-replay recovers from the unreadable snapshot");

    assert_eq!(result.stream_position, position(2));
    assert_eq!(event_store.reads_from(), vec![ReadFrom::Beginning]);

    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    let snapshot = snapshot_store
        .get(snapshot_id.as_str())
        .expect("a fresh snapshot replaces the unreadable one");
    assert_eq!(snapshot.position, position(2));
}

#[tokio::test]
async fn discard_and_replay_recovers_from_a_snapshot_ahead_of_stream() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    snapshot_store.insert(
        snapshot_id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(5), OpaqueSnapshotPayload::new(Vec::new())),
    );

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(
            WithSnapshotStore::new(&snapshot_store, &scheduler, SnapshotCadence::every_events(1))
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
        )
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("discard-and-replay recovers from the ahead-of-stream snapshot");

    assert_eq!(result.stream_position, position(2));
    let stale_resume = ReadFrom::after(position(5)).expect("resume position advances");
    assert_eq!(event_store.reads_from(), vec![stale_resume, ReadFrom::Beginning]);

    let refreshed = snapshot_store
        .get(snapshot_id.as_str())
        .expect("a fresh snapshot replaces the ahead-of-stream one");
    assert_eq!(refreshed.position, position(2));
}

#[tokio::test]
async fn builder_overrides_shape_the_appended_events() {
    #[derive(Debug, Clone, Copy)]
    struct FixedUuidGenerator(uuid::Uuid);

    impl trogon_std::NowV7 for FixedUuidGenerator {
        fn now_v7(&self) -> uuid::Uuid {
            self.0
        }
    }

    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let fixed_id = uuid::Uuid::now_v7();
    let header_name = trogon_decider_runtime::HeaderName::new("trace-id").expect("valid header name");
    let headers = trogon_decider_runtime::Headers::one(header_name, "abc-123").expect("valid header value");

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_event_id_generator(FixedUuidGenerator(fixed_id))
        .execute(&create_command(SCHEDULE_ID))
        .with_headers(headers)
        .await
        .expect("create succeeds");

    let stored = event_store.stored_events(SCHEDULE_ID);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, trogon_decider_runtime::EventId::new(fixed_id));
    assert_eq!(stored[0].headers.get_str("trace-id"), Some("abc-123"));

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause succeeds");

    assert_eq!(result.stream_position, position(2));
    assert_eq!(
        event_store.write_preconditions(),
        vec![
            StreamWritePrecondition::NoStream,
            StreamWritePrecondition::At(position(1))
        ]
    );
}

#[tokio::test]
async fn an_empty_snapshot_store_falls_back_to_full_replay() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause succeeds without a prior snapshot");

    assert_eq!(result.stream_position, position(2));
    assert_eq!(event_store.reads_from(), vec![ReadFrom::Beginning]);
    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    assert!(snapshot_store.get(snapshot_id.as_str()).is_some());
}

#[tokio::test]
async fn a_failing_snapshot_write_does_not_fail_the_command() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;
    snapshot_store.fail_writes();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds even when the snapshot write fails");

    assert_eq!(result.stream_position, position(1));
    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    assert!(snapshot_store.get(snapshot_id.as_str()).is_none());
}

#[tokio::test]
async fn a_replay_limit_bounds_the_stream_read() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_replay_limit(replay_limit(8))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause stays within the replay limit");

    assert_eq!(event_store.read_bounds(), vec![Some(9)]);
}

#[tokio::test]
async fn a_replay_limit_bounds_the_stream_read_behind_a_snapshot_store() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .with_replay_limit(replay_limit(8))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause resumed from the snapshot stays within the replay limit");

    let expected_resume = ReadFrom::after(position(1)).expect("resume position advances");
    assert_eq!(event_store.reads_from(), vec![expected_resume]);
    assert_eq!(
        event_store.read_bounds(),
        vec![Some(9)],
        "the snapshot path must bound its read like the store-less path does"
    );
}

#[tokio::test]
async fn a_replay_limit_bounds_a_discard_and_replay_read() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    let snapshot_id = WasmSnapshotId::new(module.name(), module.version(), SCHEDULE_ID);
    snapshot_store.insert(
        snapshot_id.as_str(),
        trogon_decider_runtime::Snapshot::new(position(5), OpaqueSnapshotPayload::new(Vec::new())),
    );

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(
            WithSnapshotStore::new(&snapshot_store, &scheduler, SnapshotCadence::Never)
                .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure),
        )
        .with_replay_limit(replay_limit(8))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("discard-and-replay recovers from the ahead-of-stream snapshot");

    assert_eq!(
        event_store.read_bounds(),
        vec![Some(9), Some(9)],
        "the recovery replay is bounded by the same limit as the read it replaces"
    );
}

#[tokio::test]
async fn a_stream_past_the_replay_limit_fails_before_reaching_the_guest() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause succeeds");

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_replay_limit(replay_limit(1))
        .execute(&pause_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the replay limit to reject the command");
    };

    assert!(matches!(error, WasmCommandError::ReplayLimitExceeded(_)), "{error}");
    assert_eq!(
        event_store.read_bounds(),
        vec![None, Some(2)],
        "reading one past the limit is enough to prove the stream exceeded it"
    );
    assert_eq!(
        event_store.write_preconditions(),
        vec![
            StreamWritePrecondition::NoStream,
            StreamWritePrecondition::At(position(1))
        ],
        "the rejected command must not append"
    );
}

/// Creates, pauses, resumes, and pauses a schedule, leaving four events to replay.
async fn four_event_history(module: &WasmDeciderModule, event_store: &InMemoryEventStore) {
    let runtime = DeciderRuntime::new(event_store, Wasm::new(module));
    for command in [
        create_command(SCHEDULE_ID),
        pause_command(SCHEDULE_ID),
        resume_command(SCHEDULE_ID),
        pause_command(SCHEDULE_ID),
    ] {
        runtime.execute(&command).await.expect("history builds");
    }
}

#[tokio::test]
async fn a_replay_chunk_size_walks_the_stream_in_bounded_reads() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    four_event_history(&module, &event_store).await;
    let before = event_store.read_stream_calls();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_replay_chunk_size(chunk_size(2))
        .execute(&resume_command(SCHEDULE_ID))
        .await
        .expect("resume folds every chunk of the history");

    assert_eq!(result.stream_position, position(5));
    assert_eq!(
        event_store.reads_from()[before..],
        [ReadFrom::Beginning, ReadFrom::Position(position(3))]
    );
    assert_eq!(event_store.read_bounds()[before..], [Some(2), Some(2)]);
    assert_eq!(
        event_store.write_preconditions().last().copied(),
        Some(StreamWritePrecondition::At(position(4))),
        "the append is guarded on the tail the walk was pinned to"
    );
}

#[tokio::test]
async fn a_chunk_of_one_folds_the_same_state_a_single_read_would() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    four_event_history(&module, &event_store).await;
    let before = event_store.read_stream_calls();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_replay_chunk_size(chunk_size(1))
        .execute(&resume_command(SCHEDULE_ID))
        .await
        .expect("one evolve call per event reaches the same state as one call for all of them");

    assert_eq!(result.stream_position, position(5));
    assert_eq!(
        event_store.reads_from()[before..],
        [
            ReadFrom::Beginning,
            ReadFrom::Position(position(2)),
            ReadFrom::Position(position(3)),
            ReadFrom::Position(position(4)),
        ]
    );
    assert_eq!(
        event_store.read_bounds()[before..],
        [Some(1), Some(1), Some(1), Some(1)]
    );
}

#[tokio::test]
async fn a_chunk_size_and_a_limit_read_by_whichever_is_tighter() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    four_event_history(&module, &event_store).await;
    let before = event_store.read_stream_calls();

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_replay_limit(replay_limit(3))
        .with_replay_chunk_size(chunk_size(2))
        .execute(&resume_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the replay limit to reject the command");
    };

    assert!(matches!(error, WasmCommandError::ReplayLimitExceeded(_)), "{error}");
    assert_eq!(
        event_store.read_bounds()[before..],
        [Some(2), Some(2)],
        "the chunk caps the first read and the remaining allowance caps the second"
    );
    assert_eq!(
        event_store.write_preconditions().len(),
        4,
        "the rejected command must not append"
    );
}

#[tokio::test]
async fn a_chunked_replay_resumes_from_a_snapshot_and_still_walks_the_rest() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let snapshot_store = InMemorySnapshotStore::default();
    let scheduler = ImmediateSnapshotTaskScheduler;

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::every_events(1),
        ))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    for command in [
        pause_command(SCHEDULE_ID),
        resume_command(SCHEDULE_ID),
        pause_command(SCHEDULE_ID),
    ] {
        DeciderRuntime::new(&event_store, Wasm::new(&module))
            .execute(&command)
            .await
            .expect("history builds");
    }
    let before = event_store.read_stream_calls();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_snapshot(WithSnapshotStore::new(
            &snapshot_store,
            &scheduler,
            SnapshotCadence::Never,
        ))
        .with_replay_chunk_size(chunk_size(2))
        .execute(&resume_command(SCHEDULE_ID))
        .await
        .expect("the walk resumes where the snapshot left off");

    assert_eq!(result.stream_position, position(5));
    assert_eq!(
        event_store.reads_from()[before..],
        [ReadFrom::Position(position(2)), ReadFrom::Position(position(4))],
        "the snapshot decides where the walk starts, the chunk size decides how far each step goes"
    );
}

#[test]
fn an_exhausted_fuel_budget_fails_the_load_probe() {
    let engine = WasmDeciderEngine::new(WasmEngineConfig::default().with_fuel_per_call(1)).expect("engine builds");
    assert!(WasmDeciderModule::load(engine, &schedules_wasm()).is_err());
}

#[tokio::test]
async fn the_pooling_allocator_engine_executes_the_fixture_end_to_end() {
    let engine = WasmDeciderEngine::new(
        WasmEngineConfig::default()
            .with_max_concurrent_sessions(2)
            .with_max_instances_per_session(3)
            .with_max_tables_per_session(2)
            .with_max_memories_per_session(1),
    )
    .expect("pooling-allocator engine builds");
    let module = WasmDeciderModule::load(engine, &schedules_wasm()).expect("module loads under the pooling allocator");
    let event_store = InMemoryEventStore::default();

    let create_result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds under the pooling allocator");
    assert_eq!(create_result.stream_position, position(1));

    let pause_result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause succeeds under the pooling allocator");
    assert_eq!(pause_result.stream_position, position(2));
}

fn admission_limit(value: usize) -> AdmissionLimit {
    AdmissionLimit::try_new(value).expect("test admission limit must be non-zero")
}

#[tokio::test]
async fn an_unconfigured_execution_is_never_shed() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("pause succeeds without any admission slot to claim");
}

#[tokio::test]
async fn a_shed_command_never_reaches_the_guest() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let admission = ConcurrencyAdmission::new(admission_limit(1));
    let _held = admission.admit().expect("the only slot is free");

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_admission(&admission)
        .execute(&create_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the committed slot to shed the command");
    };

    assert!(matches!(error, WasmCommandError::Overloaded(_)), "{error}");
    assert_eq!(
        event_store.reads_from(),
        Vec::new(),
        "shedding happens before the stream is read, so no wasm store was ever created"
    );
    assert_eq!(event_store.write_preconditions(), Vec::new());
}

#[tokio::test]
async fn an_execution_releases_its_admission_slot_when_it_ends() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let admission = ConcurrencyAdmission::new(admission_limit(1));

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_admission(&admission)
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");

    assert_eq!(admission.in_flight(), 0);

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_admission(&admission)
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("the slot the create returned is reusable");
}

#[tokio::test]
async fn a_failed_execution_releases_its_admission_slot() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let admission = ConcurrencyAdmission::new(admission_limit(1));

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_admission(&admission)
        .execute(&pause_command(MISSING_SCHEDULE_ID))
        .await
    else {
        panic!("expected rejection");
    };

    assert!(matches!(error, WasmCommandError::Rejected(_)), "{error}");
    assert_eq!(
        admission.in_flight(),
        0,
        "a slot released only on success would leak on every rejected command"
    );
}

/// An authorizer that grants on one claim and counts what it was asked.
#[derive(Debug)]
struct RequireClaim {
    claim: &'static str,
    calls: AtomicUsize,
}

impl RequireClaim {
    fn new(claim: &'static str) -> Self {
        Self {
            claim,
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CommandAuthorizer<CommandEnvelope> for RequireClaim {
    fn authorize(
        &self,
        principal: &CommandPrincipal,
        _command: &CommandEnvelope,
    ) -> Result<(), AuthorizationDeniedError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if principal.has_claim(self.claim) {
            Ok(())
        } else {
            Err(AuthorizationDeniedError::new(format!("{} is required", self.claim)))
        }
    }
}

fn principal(id: &str, claims: &[&str]) -> CommandPrincipal {
    CommandPrincipal::new(PrincipalKind::Agent, PrincipalId::new(id).expect("test principal id")).with_claims(
        claims
            .iter()
            .map(|claim| PrincipalClaim::new(*claim).expect("test claim"))
            .collect(),
    )
}

#[tokio::test]
async fn an_unconfigured_execution_is_never_denied() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds with no principal to check");
}

#[tokio::test]
async fn a_denied_command_never_reaches_the_guest() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let authorizer = RequireClaim::new("schedules.write");

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_authorizer(&authorizer)
        .execute(&create_command(SCHEDULE_ID))
        .with_principal(principal("agent-1", &["schedules.read"]))
        .await
    else {
        panic!("expected the missing claim to deny the command");
    };

    assert!(
        matches!(error, WasmCommandError::Unauthorized(UnauthorizedError::Denied(_))),
        "{error}"
    );
    assert_eq!(
        event_store.reads_from(),
        Vec::new(),
        "the denial lands before the guest computes a stream id, so nothing was read"
    );
    assert_eq!(event_store.write_preconditions(), Vec::new());
}

#[tokio::test]
async fn an_execution_with_an_authorizer_and_no_principal_is_denied() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let authorizer = RequireClaim::new("schedules.write");

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_authorizer(&authorizer)
        .execute(&create_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected an absent principal to be refused");
    };

    assert!(
        matches!(
            error,
            WasmCommandError::Unauthorized(UnauthorizedError::MissingPrincipal)
        ),
        "{error}"
    );
    assert_eq!(
        authorizer.calls(),
        0,
        "an absent principal is refused before any policy is consulted"
    );
    assert_eq!(event_store.write_preconditions(), Vec::new());
}

#[tokio::test]
async fn an_authorized_command_runs_as_it_would_unguarded() {
    let module = schedules_module();
    let event_store = InMemoryEventStore::default();
    let authorizer = RequireClaim::new("schedules.write");

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_authorizer(&authorizer)
        .execute(&create_command(SCHEDULE_ID))
        .with_principal(principal("agent-1", &["schedules.write"]))
        .await
        .expect("the granted claim lets the command through");

    assert_eq!(result.stream_position, position(1));
    assert_eq!(authorizer.calls(), 1);
}

fn retry_limit(value: u32) -> ConflictRetryLimit {
    ConflictRetryLimit::try_new(value).expect("test retry limit must be non-zero")
}

#[tokio::test]
async fn a_conflict_within_the_budget_is_retried_until_the_append_lands() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    event_store.contend(2);
    let reads_before_pause = event_store.read_stream_calls();

    let result = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_conflict_retry(retry_limit(3))
        .execute(&pause_command(SCHEDULE_ID))
        .await
        .expect("the pause outlasts the contention");

    assert_eq!(result.stream_position, position(2));
    assert_eq!(
        event_store.append_attempts(),
        vec![
            StreamWritePrecondition::NoStream,
            StreamWritePrecondition::At(position(1)),
            StreamWritePrecondition::At(position(1)),
            StreamWritePrecondition::At(position(1))
        ]
    );
    assert_eq!(
        event_store.read_stream_calls() - reads_before_pause,
        3,
        "a retry that skipped the replay would decide from state it already knows is stale"
    );
    assert_eq!(
        event_store.stored_event_types(SCHEDULE_ID).len(),
        2,
        "only the attempt that won the race may leave events behind"
    );
}

#[tokio::test]
async fn one_command_is_authorized_once_however_many_conflicts_it_survives() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();
    let authorizer = RequireClaim::new("schedules.write");

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    event_store.contend(2);

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_authorizer(&authorizer)
        .with_conflict_retry(retry_limit(3))
        .execute(&pause_command(SCHEDULE_ID))
        .with_principal(principal("agent-1", &["schedules.write"]))
        .await
        .expect("the pause outlasts the contention");

    assert_eq!(
        authorizer.calls(),
        1,
        "a retry re-reads and re-decides, but it is still the one command the principal submitted"
    );
}

#[tokio::test]
async fn a_conflict_that_outlives_the_budget_reaches_the_caller() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    event_store.contend(5);

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_conflict_retry(retry_limit(2))
        .execute(&pause_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the conflict to survive the budget");
    };

    assert!(matches!(error, WasmCommandError::Append(_)), "{error}");
    assert_eq!(
        event_store.append_attempts().len(),
        4,
        "one create, then two retries on top of the first pause attempt"
    );
}

#[tokio::test]
async fn without_a_configured_limit_the_first_conflict_is_the_answer() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    event_store.contend(1);

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&pause_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the conflict to reach the caller");
    };

    assert!(matches!(error, WasmCommandError::Append(_)), "{error}");
    assert_eq!(event_store.append_attempts().len(), 2);
}

#[tokio::test]
async fn a_create_command_is_not_retried_past_its_own_precondition() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();
    event_store.contend(1);

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_conflict_retry(retry_limit(3))
        .execute(&create_command(SCHEDULE_ID))
        .await
    else {
        panic!("expected the conflict to reach the caller");
    };

    assert!(matches!(error, WasmCommandError::Append(_)), "{error}");
    assert_eq!(
        event_store.append_attempts().len(),
        1,
        "re-reading cannot make a stream that now exists stop existing"
    );
}

#[tokio::test]
async fn a_caller_supplied_revision_is_not_retried_past() {
    let module = schedules_module();
    let event_store = ContendedEventStore::default();

    DeciderRuntime::new(&event_store, Wasm::new(&module))
        .execute(&create_command(SCHEDULE_ID))
        .await
        .expect("create succeeds");
    event_store.contend(1);

    let Err(error) = DeciderRuntime::new(&event_store, Wasm::new(&module))
        .with_conflict_retry(retry_limit(3))
        .execute(&pause_command(SCHEDULE_ID))
        .with_expected_revision(position(1))
        .await
    else {
        panic!("expected the conflict to reach the caller");
    };

    assert!(matches!(error, WasmCommandError::Append(_)), "{error}");
    assert_eq!(
        event_store.append_attempts().len(),
        2,
        "the conflict is the answer the caller asked for by naming a revision"
    );
}
