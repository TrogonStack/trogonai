use async_nats::header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_MESSAGE_ID};
use trogon_decider_nats::{StreamSubject, TROGON_EVENT_TYPE, append_stream};
use trogon_decider_runtime::{
    CommandError, CommandExecution, DecisionError, ImmediateSnapshotTaskScheduler, SnapshotTypeName, Snapshots,
    StoreError,
};
use trogon_nats::jetstream::mocks::MockJetStreamPublishMessage;

use super::*;
use crate::commands::domain as command_domain;
use crate::constants::DEFAULT_SNAPSHOT_CADENCE;
use crate::{
    CreateSchedule, GetSchedule, ListSchedules, MessageContent, MessageEnvelope, MessageHeaders, PauseSchedule,
    RemoveSchedule, ResumeSchedule, Schedule, ScheduleEventDelivery, ScheduleEventSchedule, ScheduleEventStatus,
    ScheduleWriteCondition,
};

fn position(value: u64) -> StreamPosition {
    StreamPosition::try_new(value).expect("test stream position must be non-zero")
}
fn command_schedule_id(id: &str) -> command_domain::ScheduleId {
    command_domain::ScheduleId::from_recorded(id).unwrap()
}

fn base_schedule(id: &str) -> Schedule {
    Schedule {
        id: crate::queries::ScheduleId::from_recorded(id).unwrap().to_string(),
        status: ScheduleEventStatus::Scheduled,
        completed: false,
        next_occurrence_at: None,
        last_occurrence_at: None,
        catchup_window: None,
        schedule: ScheduleEventSchedule::Every {
            every: std::time::Duration::from_secs(30),
            starts_at: None,
        },
        delivery: ScheduleEventDelivery::NatsMessage {
            subject: "agent.run".to_string(),
            ttl: None,
            source: None,
        },
        message: MessageEnvelope {
            // Mirrors the content type the command domain emits by default
            // (`MessageContent::from_static`), proving content type round-trips.
            content: MessageContent::from_static(
                "application/octet-stream",
                r#"{"kind":"0198fa2f6d0a7b1a8cf9f762e73a1c19"}"#,
            ),
            headers: MessageHeaders::default(),
        },
    }
}

fn command_base_schedule(id: &str) -> CreateSchedule {
    CreateSchedule {
        catchup_window: None,
        id: command_schedule_id(id),
        status: command_domain::ScheduleEventStatus::Scheduled,
        schedule: command_domain::Schedule::every(std::time::Duration::from_secs(30)).unwrap(),
        delivery: command_domain::Delivery::nats_event("agent.run").unwrap(),
        message: command_domain::ScheduleMessage {
            content: command_domain::MessageContent::from_static(r#"{"kind":"0198fa2f6d0a7b1a8cf9f762e73a1c19"}"#),
            headers: command_domain::ScheduleHeaders::default(),
        },
    }
}

fn expected_schedule(id: &str) -> Schedule {
    base_schedule(id)
}

#[tokio::test]
async fn mock_scheduler_store_covers_crud_and_read_model() {
    let store = MockSchedulerStore::new();
    store.seed_schedule(base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c12"));

    let seeded = store
        .get_schedule(GetSchedule::new(
            crate::queries::ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c12").unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seeded, expected_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c12"));

    CommandExecution::new(&store, &command_base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c11"))
        .execute()
        .await
        .unwrap();
    let alpha = store
        .get_schedule(GetSchedule::new(
            crate::queries::ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c11").unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(alpha, expected_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c11"));

    CommandExecution::new(
        &store,
        &PauseSchedule::new(command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c11")),
    )
    .with_snapshot(Snapshots::new(&store, DEFAULT_SNAPSHOT_CADENCE))
    .with_task_runtime(ImmediateSnapshotTaskScheduler)
    .execute()
    .await
    .unwrap();
    assert_eq!(
        store
            .get_schedule(GetSchedule::new(
                crate::queries::ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c11").unwrap()
            ))
            .await
            .unwrap()
            .unwrap()
            .status,
        ScheduleEventStatus::Paused
    );

    let listed = store.list_schedules(ListSchedules).await.unwrap();
    assert_eq!(listed.len(), 2);

    CommandExecution::new(
        &store,
        &RemoveSchedule::new(command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c11")),
    )
    .with_snapshot(Snapshots::new(&store, DEFAULT_SNAPSHOT_CADENCE))
    .with_task_runtime(ImmediateSnapshotTaskScheduler)
    .execute()
    .await
    .unwrap();
    assert!(
        store
            .get_schedule(GetSchedule::new(
                crate::queries::ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c11").unwrap()
            ))
            .await
            .unwrap()
            .is_none()
    );

    let deleted_error = CommandExecution::new(&store, &command_base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c11"))
        .execute()
        .await
        .unwrap_err();
    assert!(matches!(
        deleted_error,
        CommandError::Store(StoreError::Append(SchedulerError::OptimisticConcurrencyConflict {
            expected: StreamWritePrecondition::NoStream,
            current_position: Some(_),
            ..
        }))
    ));
}

#[tokio::test]
async fn mock_scheduler_store_rejects_invalid_specs_and_state_errors() {
    let store = MockSchedulerStore::new();
    let invalid_error = command_domain::SamplingSource::latest_from_subject("sensors.>").unwrap_err();
    assert!(matches!(
        invalid_error,
        command_domain::SamplingSubjectError::Invalid { .. }
    ));

    CommandExecution::new(&store, &command_base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c11"))
        .execute()
        .await
        .unwrap();
    let same_state_error = CommandExecution::new(
        &store,
        &ResumeSchedule::new(command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c11")),
    )
    .with_snapshot(Snapshots::new(&store, DEFAULT_SNAPSHOT_CADENCE))
    .with_task_runtime(ImmediateSnapshotTaskScheduler)
    .execute()
    .await
    .unwrap_err();
    assert!(matches!(
        same_state_error,
        CommandError::Decision(DecisionError::Rejected(
            crate::ResumeScheduleError::AlreadyActive { .. }
        ))
    ));

    let missing_error = CommandExecution::new(
        &store,
        &PauseSchedule::new(command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c14")),
    )
    .with_snapshot(Snapshots::new(&store, DEFAULT_SNAPSHOT_CADENCE))
    .with_task_runtime(ImmediateSnapshotTaskScheduler)
    .execute()
    .await
    .unwrap_err();
    assert!(matches!(
        missing_error,
        CommandError::Decision(DecisionError::Rejected(
            crate::PauseScheduleError::ScheduleNotFound { .. }
        ))
    ));
}

#[test]
fn ensure_write_condition_covers_accept_and_conflict_paths() {
    ScheduleWriteCondition::MustNotExist
        .ensure("0198fa2f6d0a7b1a8cf9f762e73a1c11", ScheduleWriteState::new(None, false))
        .unwrap();
    ScheduleWriteCondition::MustBeAtPosition(position(3))
        .ensure(
            "0198fa2f6d0a7b1a8cf9f762e73a1c11",
            ScheduleWriteState::new(Some(position(3)), true),
        )
        .unwrap();

    let error = ScheduleWriteCondition::MustNotExist
        .ensure(
            "0198fa2f6d0a7b1a8cf9f762e73a1c11",
            ScheduleWriteState::new(Some(position(4)), true),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        SchedulerError::OptimisticConcurrencyConflict {
            current_position: Some(_),
            ..
        }
    ));

    let error = ScheduleWriteCondition::MustBeAtPosition(position(3))
        .ensure(
            "0198fa2f6d0a7b1a8cf9f762e73a1c11",
            ScheduleWriteState::new(Some(position(4)), true),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        SchedulerError::OptimisticConcurrencyConflict {
            current_position: Some(_),
            ..
        }
    ));
}

fn created_event(
    id: &str,
    schedule: ScheduleEventSchedule,
    delivery: ScheduleEventDelivery,
    message: MessageEnvelope,
) -> v1::ScheduleEvent {
    v1::ScheduleEvent {
        event: Some(
            v1::ScheduleCreated {
                schedule_id: command_schedule_id(id).to_string(),
                status: MessageField::some(v1::ScheduleStatus {
                    kind: Some(v1::schedule_status::Scheduled {}.into()),
                }),
                schedule: MessageField::some(v1::Schedule::try_from(&schedule).unwrap()),
                delivery: MessageField::some(v1::Delivery::try_from(&delivery).unwrap()),
                message: MessageField::some(v1::Message::from(&message)),
            }
            .into(),
        ),
    }
}

fn lifecycle_event(case: ScheduleEventCase) -> v1::ScheduleEvent {
    v1::ScheduleEvent { event: Some(case) }
}

async fn append_events(
    store: &MockSchedulerStore,
    id: &str,
    events: &[v1::ScheduleEvent],
    precondition: StreamWritePrecondition,
) -> Result<(), SchedulerError> {
    let encoded = events.iter().map(encode_event).collect();
    let stream_id = command_schedule_id(id);
    store
        .append_stream(AppendStreamRequest {
            stream_id: &stream_id,
            stream_write_precondition: precondition,
            events: encoded,
        })
        .await
        .map(|_| ())
}

fn dt(seconds: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc.timestamp_opt(seconds, 0).single().unwrap()
}

fn rich_delivery() -> ScheduleEventDelivery {
    ScheduleEventDelivery::NatsMessage {
        subject: "agent.run".to_string(),
        ttl: Some(std::time::Duration::from_secs(30)),
        source: Some(ScheduleEventSamplingSource::LatestFromSubject {
            subject: "sensors.temp".to_string(),
        }),
    }
}

fn rich_message() -> MessageEnvelope {
    MessageEnvelope {
        content: MessageContent::from_static("text/plain", "hi"),
        headers: MessageHeaders::from_pairs([("x-kind", "0198fa2f6d0a7b1a8cf9f762e73a1c19")]),
    }
}

#[tokio::test]
async fn append_round_trips_every_schedule_kind() {
    let store = MockSchedulerStore::new();
    let kinds = [
        (
            "0198fa2f6d0a7b1a8cf9f762e73a1c31",
            ScheduleEventSchedule::At { at: dt(1_700_000_000) },
        ),
        (
            "0198fa2f6d0a7b1a8cf9f762e73a1c32",
            ScheduleEventSchedule::Cron {
                expr: "0 * * * *".to_string(),
                timezone: Some("UTC".to_string()),
                timezone_version: Some("2025b".to_string()),
            },
        ),
        (
            "0198fa2f6d0a7b1a8cf9f762e73a1c33",
            ScheduleEventSchedule::RRule {
                dtstart: dt(1_700_000_000),
                rrule: "FREQ=DAILY".to_string(),
                timezone: Some("UTC".to_string()),
                timezone_version: Some("2025b".to_string()),
                rdate: vec![dt(1_700_000_100)],
                exdate: vec![dt(1_700_000_200)],
            },
        ),
    ];
    for (id, schedule) in kinds {
        append_events(
            &store,
            id,
            &[created_event(id, schedule.clone(), rich_delivery(), rich_message())],
            StreamWritePrecondition::NoStream,
        )
        .await
        .unwrap();
        let got = store
            .get_schedule(GetSchedule::new(crate::queries::ScheduleId::from_recorded(id).unwrap()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.schedule, schedule, "{id}");
        assert!(matches!(
            got.delivery,
            ScheduleEventDelivery::NatsMessage {
                ttl: Some(_),
                source: Some(_),
                ..
            }
        ));
        assert_eq!(got.message.headers.as_slice().len(), 1);
    }
}

#[tokio::test]
async fn append_projects_full_lifecycle_and_reads_stream() {
    let store = MockSchedulerStore::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c11";
    append_events(
        &store,
        id,
        &[created_event(
            id,
            ScheduleEventSchedule::Every {
                every: std::time::Duration::from_secs(30),
                starts_at: None,
            },
            rich_delivery(),
            rich_message(),
        )],
        StreamWritePrecondition::NoStream,
    )
    .await
    .unwrap();

    append_events(
        &store,
        id,
        &[
            lifecycle_event(
                v1::ScheduleOccurrenceScheduled {
                    schedule_id: command_schedule_id(id).to_string(),
                    occurrence_sequence: Some(1),
                    occurrence_at: MessageField::none(),
                    scheduled_at: MessageField::none(),
                }
                .into(),
            ),
            lifecycle_event(
                v1::ScheduleOccurrenceRecorded {
                    expired: None,
                    schedule_id: command_schedule_id(id).to_string(),
                    occurrence_sequence: Some(1),
                    occurrence_at: MessageField::none(),
                    recorded_at: MessageField::none(),
                }
                .into(),
            ),
            lifecycle_event(
                v1::SchedulePaused {
                    schedule_id: command_schedule_id(id).to_string(),
                }
                .into(),
            ),
            lifecycle_event(
                v1::ScheduleResumed {
                    schedule_id: command_schedule_id(id).to_string(),
                }
                .into(),
            ),
            lifecycle_event(
                v1::ScheduleCompleted {
                    schedule_id: command_schedule_id(id).to_string(),
                    last_occurrence_sequence: Some(1),
                }
                .into(),
            ),
        ],
        StreamWritePrecondition::StreamExists,
    )
    .await
    .unwrap();

    let completed = store
        .get_schedule(GetSchedule::new(crate::queries::ScheduleId::from_recorded(id).unwrap()))
        .await
        .unwrap()
        .unwrap();
    assert!(completed.completed);

    let stream_id = command_schedule_id(id);
    let from_start = store
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert!(from_start.events.len() >= 6);
    let from_position = store
        .read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Position(position(3)),
        })
        .await
        .unwrap();
    assert!(from_position.events.len() < from_start.events.len());

    append_events(
        &store,
        id,
        &[lifecycle_event(
            v1::ScheduleRemoved {
                schedule_id: command_schedule_id(id).to_string(),
            }
            .into(),
        )],
        StreamWritePrecondition::StreamExists,
    )
    .await
    .unwrap();
    assert!(
        store
            .get_schedule(GetSchedule::new(crate::queries::ScheduleId::from_recorded(id).unwrap()))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn append_enforces_write_preconditions() {
    let store = MockSchedulerStore::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c34";
    let create = created_event(
        id,
        ScheduleEventSchedule::Every {
            every: std::time::Duration::from_secs(30),
            starts_at: None,
        },
        rich_delivery(),
        rich_message(),
    );

    assert!(matches!(
        append_events(
            &store,
            id,
            std::slice::from_ref(&create),
            StreamWritePrecondition::StreamExists
        )
        .await
        .unwrap_err(),
        SchedulerError::OptimisticConcurrencyConflict { .. }
    ));

    append_events(&store, id, std::slice::from_ref(&create), StreamWritePrecondition::Any)
        .await
        .unwrap();

    assert!(
        append_events(
            &store,
            id,
            std::slice::from_ref(&create),
            StreamWritePrecondition::NoStream
        )
        .await
        .is_err()
    );
    assert!(
        append_events(
            &store,
            id,
            std::slice::from_ref(&create),
            StreamWritePrecondition::At(position(99))
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn append_pause_without_prior_create_is_an_error() {
    let store = MockSchedulerStore::new();
    let result = append_events(
        &store,
        "0198fa2f6d0a7b1a8cf9f762e73a1c35",
        &[lifecycle_event(
            v1::SchedulePaused {
                schedule_id: "0198fa2f6d0a7b1a8cf9f762e73a1c35".to_string(),
            }
            .into(),
        )],
        StreamWritePrecondition::Any,
    )
    .await;
    assert!(result.is_err());
}

#[derive(Debug, thiserror::Error)]
enum SnapshotFixtureError {
    #[error("snapshot encoding failed")]
    Encode,
    #[error("snapshot type unavailable")]
    Type,
}

struct UnencodableSnapshot;

impl SnapshotType for UnencodableSnapshot {
    type Error = trogon_decider_runtime::InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        SnapshotTypeName::new("tests.scheduler.snapshot")
    }
}

impl SnapshotPayloadEncode for UnencodableSnapshot {
    type Error = SnapshotFixtureError;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Err(SnapshotFixtureError::Encode)
    }
}

#[derive(Debug)]
struct UnresolvableSnapshot;

impl SnapshotType for UnresolvableSnapshot {
    type Error = SnapshotFixtureError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        Err(SnapshotFixtureError::Type)
    }
}

impl SnapshotPayloadEncode for UnresolvableSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(Vec::new())
    }
}

impl SnapshotPayloadDecode for UnresolvableSnapshot {
    type Error = std::convert::Infallible;

    fn decode(_payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Ok(Self)
    }
}

#[tokio::test]
async fn snapshot_failures_preserve_their_sources_without_persisting_partial_state() {
    let store = MockSchedulerStore::new();
    let id = command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c35");
    let encoding = store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: &id,
            snapshot: Snapshot::new(position(7), UnencodableSnapshot),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        std::error::Error::source(&encoding)
            .unwrap()
            .downcast_ref::<SnapshotFixtureError>(),
        Some(SnapshotFixtureError::Encode)
    ));

    let type_error = store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: &id,
            snapshot: Snapshot::new(position(7), UnresolvableSnapshot),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        std::error::Error::source(&type_error)
            .unwrap()
            .downcast_ref::<SnapshotFixtureError>(),
        Some(SnapshotFixtureError::Type)
    ));
    let result: Result<ReadSnapshotResponse<UnresolvableSnapshot>, _> =
        store.read_snapshot(ReadSnapshotRequest { snapshot_id: &id }).await;
    assert!(matches!(
        std::error::Error::source(&result.unwrap_err())
            .unwrap()
            .downcast_ref::<SnapshotFixtureError>(),
        Some(SnapshotFixtureError::Type)
    ));
    assert!(store.command_snapshots.lock().unwrap().is_empty());
}

#[tokio::test]
async fn lifecycle_commands_share_the_scheduler_snapshot_cadence() {
    let store = MockSchedulerStore::new();
    let create = command_base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c35");
    CommandExecution::new(&store, &create).execute().await.unwrap();

    let pause = PauseSchedule::new(create.id.clone());
    let resume = ResumeSchedule::new(create.id.clone());
    let snapshots = || Snapshots::new(&store, DEFAULT_SNAPSHOT_CADENCE);
    let read = || {
        store
            .read_command_snapshot::<crate::state_v1::State>(&create.id.to_string())
            .unwrap()
    };
    for _ in 0..15 {
        CommandExecution::new(&store, &pause)
            .with_snapshot(snapshots())
            .with_task_runtime(ImmediateSnapshotTaskScheduler)
            .execute()
            .await
            .unwrap();
        CommandExecution::new(&store, &resume)
            .with_snapshot(snapshots())
            .with_task_runtime(ImmediateSnapshotTaskScheduler)
            .execute()
            .await
            .unwrap();
    }
    assert!(read().is_none());

    let paused = CommandExecution::new(&store, &pause)
        .with_snapshot(snapshots())
        .with_task_runtime(ImmediateSnapshotTaskScheduler)
        .execute()
        .await
        .unwrap();
    let snapshot = read().unwrap();
    assert_eq!(snapshot.position, position(32));
    assert_eq!(&snapshot.payload, paused.state.as_ref());
}

#[tokio::test]
async fn snapshot_round_trip_preserves_position_and_rejects_corrupt_payload() {
    let store = MockSchedulerStore::new();
    let id = command_schedule_id("0198fa2f6d0a7b1a8cf9f762e73a1c35");
    let state = crate::state_v1::State::default();
    store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: &id,
            snapshot: Snapshot::new(position(7), state.clone()),
        })
        .await
        .unwrap();
    let loaded: ReadSnapshotResponse<crate::state_v1::State> = store
        .read_snapshot(ReadSnapshotRequest { snapshot_id: &id })
        .await
        .unwrap();
    let snapshot = loaded.snapshot.unwrap();
    assert_eq!(snapshot.position, position(7));
    assert_eq!(snapshot.payload, state);

    let snapshot_type = crate::state_v1::State::snapshot_type().unwrap();
    store
        .command_snapshots
        .lock()
        .unwrap()
        .get_mut(snapshot_type.as_ref())
        .unwrap()
        .get_mut(&id.to_string())
        .unwrap()
        .payload = vec![0xff];
    let corrupt: Result<ReadSnapshotResponse<crate::state_v1::State>, _> =
        store.read_snapshot(ReadSnapshotRequest { snapshot_id: &id }).await;
    assert!(matches!(corrupt.unwrap_err(), SchedulerError::Event { .. }));
}

#[tokio::test]
async fn resume_without_a_created_schedule_is_rejected() {
    let store = MockSchedulerStore::new();
    let id = "0198fa2f6d0a7b1a8cf9f762e73a1c35";
    let error = append_events(
        &store,
        id,
        &[lifecycle_event(
            v1::ScheduleResumed {
                schedule_id: id.to_string(),
            }
            .into(),
        )],
        StreamWritePrecondition::Any,
    )
    .await
    .unwrap_err();
    assert!(matches!(error, SchedulerError::Event { .. }));
    assert!(
        store
            .get_schedule(GetSchedule::new(crate::queries::ScheduleId::from_recorded(id).unwrap()))
            .await
            .unwrap()
            .is_none()
    );
}

#[derive(Default)]
struct ResumeAppendProbe {
    store: MockSchedulerStore,
    requests: Mutex<Vec<(CommandScheduleId, StreamWritePrecondition, Vec<Event>)>>,
}

impl StreamRead<CommandScheduleId> for ResumeAppendProbe {
    type Error = SchedulerError;

    async fn read_stream(
        &self,
        request: ReadStreamRequest<'_, CommandScheduleId>,
    ) -> Result<ReadStreamResponse, Self::Error> {
        self.store.read_stream(request).await
    }
}

impl StreamAppend<CommandScheduleId> for ResumeAppendProbe {
    type Error = SchedulerError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, CommandScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        self.requests.lock().unwrap().push((
            request.stream_id.clone(),
            request.stream_write_precondition,
            request.events.clone(),
        ));
        self.store.append_stream(request).await
    }
}

#[tokio::test]
async fn resume_marshals_one_event_at_the_observed_stream_position() {
    let probe = ResumeAppendProbe::default();
    let raw = "sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c11";
    let mut create = command_base_schedule(raw);
    create.status = command_domain::ScheduleEventStatus::Paused;
    CommandExecution::new(&probe, &create).execute().await.unwrap();

    CommandExecution::new(&probe, &ResumeSchedule::new(create.id.clone()))
        .execute()
        .await
        .unwrap();

    let requests = probe.requests.into_inner().unwrap();
    assert_eq!(requests.len(), 2);
    let (id, guard, events) = &requests[1];
    assert_eq!(id, &create.id);
    assert_eq!(*guard, StreamWritePrecondition::At(position(1)));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].r#type, "trogonai.scheduler.schedules.v1.ScheduleResumed");
    // Compare against the wire contract independently of the production serializer.
    assert_eq!(events[0].content, [b"\x0a\x28".as_slice(), raw.as_bytes()].concat());

    let publisher = MockJetStreamPublishMessage::new();
    for (stream_id, precondition, batch) in &requests {
        let subject = StreamSubject::new(crate::nats::event_subject(stream_id)).unwrap();
        let expected = match precondition {
            StreamWritePrecondition::NoStream => 0,
            StreamWritePrecondition::At(position) => position.as_u64(),
            other => panic!("unexpected precondition {other:?}"),
        };
        append_stream(&publisher, subject, Some(expected), batch).await.unwrap();
    }
    let messages = publisher.published_messages();
    assert_eq!(messages.len(), 2);
    let message = &messages[1];
    assert_eq!(
        message.subject,
        "scheduler.schedules.events.0198fa2f6d0a7b1a8cf9f762e73a1c11"
    );
    assert_eq!(message.payload.as_ref(), events[0].content.as_slice());
    let headers = message.headers.as_ref().unwrap();
    assert_eq!(headers.get(TROGON_EVENT_TYPE).unwrap().as_str(), events[0].r#type);
    assert_eq!(headers.get(NATS_MESSAGE_ID).unwrap().as_str(), events[0].id.to_string());
    assert_eq!(headers.get(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE).unwrap().as_str(), "1");
}

#[tokio::test]
async fn deleted_resume_never_reaches_the_append_boundary() {
    let probe = ResumeAppendProbe::default();
    let create = command_base_schedule("0198fa2f6d0a7b1a8cf9f762e73a1c11");
    let created = CommandExecution::new(&probe.store, &create).execute().await.unwrap();
    assert_eq!(created.terminal_reason, None);
    let removed = CommandExecution::new(&probe.store, &RemoveSchedule::new(create.id.clone()))
        .execute()
        .await
        .unwrap();
    assert_eq!(removed.terminal_reason, Some(crate::ScheduleTerminalReason::Removed));

    let result = CommandExecution::new(&probe, &ResumeSchedule::new(create.id.clone()))
        .execute()
        .await;
    assert!(matches!(
        result,
        Err(CommandError::Decision(DecisionError::Terminal {
            state,
            reason: crate::ScheduleTerminalReason::Removed
        })) if state == removed.state
    ));
    assert!(probe.requests.into_inner().unwrap().is_empty());
}
