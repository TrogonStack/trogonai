use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::sync::Notify;
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution, Decider, DecisionError, EventData,
    EventDecode, Evolve, ReadFrom, ReadSnapshotRequest, ReadSnapshotResponse, ReadStreamRequest, ReadStreamResponse,
    Snapshot, SnapshotRead, SnapshotWrite, Snapshots, StoreError, StreamAppend, StreamEvent, StreamPosition,
    StreamRead, StreamWritePrecondition, TokioSnapshotTaskScheduler, WriteSnapshotRequest,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_scheduler::constants::DEFAULT_SNAPSHOT_CADENCE;
use trogon_scheduler::{
    CreateSchedule, PauseSchedule, RemoveSchedule, ResumeSchedule, ScheduleEventCase, ScheduleOutcome, SchedulerError,
    commands::domain::{
        Delivery, MessageContent, Schedule, ScheduleEventStatus, ScheduleHeaders, ScheduleId, ScheduleMessage,
    },
    connect_store, state_v1,
    store::EventStore,
    v1,
};

type ScheduleState = <ResumeSchedule as Decider>::State;

struct HeldAppend<'a> {
    store: &'a EventStore,
    paused: StreamPosition,
    decided: Notify,
    release: Notify,
}

impl StreamRead<ScheduleId> for HeldAppend<'_> {
    type Error = SchedulerError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        self.store.read_stream(request).await
    }
}

impl StreamAppend<ScheduleId> for HeldAppend<'_> {
    type Error = SchedulerError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        assert_eq!(
            request.stream_write_precondition,
            StreamWritePrecondition::At(self.paused)
        );
        assert_eq!(request.events.len(), 1);
        let candidate = &request.events[0];
        assert!(matches!(
            v1::ScheduleEvent::decode(EventData::new(&candidate.r#type, &candidate.content)),
            Ok(Some(v1::ScheduleEvent {
                event: Some(ScheduleEventCase::ScheduleResumed(resume)),
            })) if resume.schedule_id == request.stream_id.to_string()
        ));
        self.decided.notify_one();
        self.release.notified().await;
        self.store.append_stream(request).await
    }
}

fn replay(mut state: ScheduleState, events: &[StreamEvent]) -> Result<ScheduleState> {
    for event in events {
        let decoded = event.decode::<v1::ScheduleEvent>()?.context("unexpected event type")?;
        state = state.evolve(&decoded)?;
    }
    Ok(state)
}

fn agrees_with_history(
    snapshot: &Snapshot<state_v1::State>,
    suffix: &ReadStreamResponse,
    history: &ReadStreamResponse,
) -> Result<bool> {
    let boundary = history
        .events
        .iter()
        .position(|event| event.stream_position == snapshot.position)
        .context("snapshot boundary is absent from the retained history")?;
    Ok(suffix.current_position == history.current_position
        && suffix.events == history.events[boundary + 1..]
        && replay(ScheduleState::try_from(snapshot.payload.clone())?, &suffix.events)?
            == replay(ScheduleState::default(), &history.events)?)
}

#[tokio::test]
async fn removal_fences_an_already_decided_resume_and_replay_preserves_deletion() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let first = connect_store(server.client().await).await?.event_store;
    let second = connect_store(server.client().await).await?.event_store;
    let id: ScheduleId = uuid::Uuid::new_v4().into();
    let create = CreateSchedule {
        id: id.clone(),
        catchup_window: None,
        status: ScheduleEventStatus::Paused,
        schedule: Schedule::every(Duration::from_secs(30))?,
        delivery: Delivery::nats_event("scheduler.test")?,
        message: ScheduleMessage {
            content: MessageContent::json("{}"),
            headers: ScheduleHeaders::default(),
        },
    };
    CommandExecution::new(&first, &create).execute().await?;
    let resume = ResumeSchedule::new(id.clone());
    let positive = CommandExecution::new(&first, &resume).execute().await?;
    assert_eq!(
        positive.state().state.as_ref().and_then(|v| v.as_known()),
        Some(state_v1::StateValue::STATE_VALUE_PRESENT_ENABLED)
    );
    let paused = CommandExecution::new(&first, &PauseSchedule::new(id.clone()))
        .execute()
        .await?;
    let (paused_position, _, paused_state) = paused.into_parts();
    let snapshot: Snapshot<state_v1::State> = Snapshot::new(paused_position, paused_state.into());
    first
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: &id,
            snapshot: snapshot.clone(),
        })
        .await?;

    let held = HeldAppend {
        store: &second,
        paused: paused_position,
        decided: Notify::new(),
        release: Notify::new(),
    };
    let stale = CommandExecution::new(&held, &resume).execute_observed();
    tokio::pin!(stale);
    tokio::select! {
        _ = held.decided.notified() => {}
        _ = &mut stale => bail!("resume completed before reaching the append barrier"),
    }
    let removed = CommandExecution::new(&first, &RemoveSchedule::new(id.clone()))
        .execute()
        .await?;
    let (removed_position, _, removed_state) = removed.into_parts();
    assert!(removed_position > paused_position);
    assert_eq!(
        removed_state.state.as_ref().and_then(|v| v.as_known()),
        Some(state_v1::StateValue::STATE_VALUE_DELETED)
    );
    held.release.notify_one();
    let attempted = stale.await;
    assert_eq!(attempted.observed, Some(paused_position));
    assert!(matches!(
        attempted.result,
        Err(CommandError::Store(StoreError::Append(SchedulerError::OptimisticConcurrencyConflict {
            id: stream_id,
            expected: StreamWritePrecondition::At(previous),
            current_position: Some(current),
        }))) if stream_id == id.to_string() && previous == paused_position && current == removed_position
    ));

    let fresh = connect_store(server.client().await).await?.event_store;
    let persisted: ReadSnapshotResponse<state_v1::State> =
        fresh.read_snapshot(ReadSnapshotRequest { snapshot_id: &id }).await?;
    let persisted = persisted.snapshot.context("missing paused snapshot")?;
    assert_eq!(persisted, snapshot);
    let history = fresh
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::Beginning,
        })
        .await?;
    let suffix = fresh
        .read_stream(ReadStreamRequest {
            stream_id: &id,
            from: ReadFrom::after(persisted.position)?,
        })
        .await?;
    assert_eq!(history.current_position, Some(removed_position));
    assert_eq!(history.events.len(), 4);
    assert_eq!(suffix.events.len(), 1);
    let removal = suffix.events[0]
        .decode::<v1::ScheduleEvent>()?
        .context("missing removal")?;
    assert!(matches!(removal.event, Some(ScheduleEventCase::ScheduleRemoved(_))));
    assert_eq!(suffix.events[0].stream_position, removed_position);
    assert!(agrees_with_history(&persisted, &suffix, &history)?);
    assert_eq!(replay(ScheduleState::default(), &history.events)?, removed_state);
    let omitted = ReadStreamResponse {
        events: Vec::new(),
        ..suffix
    };
    assert!(!agrees_with_history(&persisted, &omitted, &history)?);

    let recovered = CommandExecution::new(&fresh, &resume)
        .with_snapshot(Snapshots::new(&fresh, DEFAULT_SNAPSHOT_CADENCE))
        .with_task_runtime(TokioSnapshotTaskScheduler)
        .execute_observed()
        .await;
    assert_eq!(recovered.observed, Some(removed_position));
    assert!(matches!(
        recovered.result,
        Err(CommandError::Decision(DecisionError::Terminal(
            ScheduleOutcome::Removed
        )))
    ));
    assert_eq!(
        fresh
            .read_stream(ReadStreamRequest {
                stream_id: &id,
                from: ReadFrom::Beginning
            })
            .await?,
        history
    );
    Ok(())
}
