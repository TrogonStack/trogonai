//! Snapshot storage retains its payload type when replay state uses a local wrapper.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::convert::Infallible;
use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};
use trogon_decider_runtime::{
    AppendStreamRequest, CommandError, Decider, DeciderRuntime, Decision, DiscardAndReplaySnapshotFailure, Event,
    EventData, EventDecode, EventEncode, EventId, EventIdentity, EventType, Evolve, Headers,
    ImmediateSnapshotTaskScheduler, InMemoryStore, InvalidSnapshotTypeNameError, Native, ReadSnapshotRequest,
    ReadSnapshotResponse, ReplayError, ReplayLimit, Snapshot, SnapshotCadence, SnapshotPayloadData,
    SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotRead, SnapshotType, SnapshotTypeName, SnapshotWrite,
    Snapshots, StateSnapshot, StoreError, StreamAppend, StreamAppendError, StreamPosition, StreamWritePrecondition,
    WritePrecondition, WriteSnapshotRequest,
};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CounterPayload {
    total: u64,
}

impl SnapshotType for CounterPayload {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        SnapshotTypeName::new("test.counter.v1.State")
    }
}

impl SnapshotPayloadEncode for CounterPayload {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl SnapshotPayloadDecode for CounterPayload {
    type Error = serde_json::Error;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        serde_json::from_slice(payload.payload)
    }
}

// The attempt can move between workers without sharing the state.
#[derive(Debug)]
struct CounterState(CounterPayload, std::marker::PhantomData<std::cell::Cell<()>>);

impl Default for CounterState {
    fn default() -> Self {
        Self(CounterPayload { total: 10 }, std::marker::PhantomData)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("counter total {0} is below the initial value")]
struct InvalidTotalError(u64);

impl TryFrom<CounterPayload> for CounterState {
    type Error = InvalidTotalError;

    fn try_from(payload: CounterPayload) -> Result<Self, Self::Error> {
        if payload.total < 10 {
            return Err(InvalidTotalError(payload.total));
        }
        Ok(Self(payload, std::marker::PhantomData))
    }
}

impl From<CounterState> for CounterPayload {
    fn from(state: CounterState) -> Self {
        state.0
    }
}

impl AsRef<CounterPayload> for CounterState {
    fn as_ref(&self) -> &CounterPayload {
        &self.0
    }
}

impl StateSnapshot for CounterState {
    type Payload = CounterPayload;
}

impl Evolve<Added> for CounterState {
    type Error = Infallible;

    fn evolve(self, event: &Added) -> Result<Self, Self::Error> {
        let mut state = self;
        state.0.total += event.amount;
        Ok(state)
    }
}

impl trogon_decider_runtime::Terminal for CounterState {
    type Reason = std::convert::Infallible;

    fn terminal_reason(_: trogon_decider_runtime::TerminalCheck<Self>) -> Option<Self::Reason> {
        None
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Added {
    amount: u64,
}

impl EventIdentity for Added {}

impl EventType for Added {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok("test.counter.v1.Added")
    }
}

impl EventEncode for Added {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for Added {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        serde_json::from_slice(event.payload).map(Some)
    }
}

struct Add {
    amount: u64,
}

impl Decider for Add {
    type StreamId = str;
    type State = CounterState;
    type Event = Added;
    type DecideError = Infallible;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        "counter-1"
    }

    fn decide(
        _state: trogon_decider_runtime::Active<Self::State>,
        command: &Self,
    ) -> Result<Decision<Self>, Self::DecideError> {
        Ok(Decision::event(Added { amount: command.amount }))
    }
}

fn stored_event(id: u128, amount: u64) -> Event {
    let event = Added { amount };
    Event {
        id: EventId::new(Uuid::from_u128(id)),
        r#type: event.event_type().unwrap().to_string(),
        content: event.encode().unwrap(),
        headers: Headers::empty(),
    }
}

fn assert_send(_: &impl Send) {}

#[tokio::test]
async fn restores_payload_and_replays_suffix_before_persisting_the_next_payload() {
    let store = InMemoryStore::new();
    store
        .append_stream(AppendStreamRequest {
            stream_id: "counter-1",
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![stored_event(1, 20), stored_event(2, 3)],
        })
        .await
        .unwrap();
    store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: "counter-1",
            snapshot: Snapshot::new(StreamPosition::try_new(1).unwrap(), CounterPayload { total: 30 }),
        })
        .await
        .unwrap();

    let runtime = DeciderRuntime::new(&store, Native)
        .with_snapshot(Snapshots::new(&store, SnapshotCadence::EveryEvents(NonZeroU64::MIN)))
        .with_task_runtime(ImmediateSnapshotTaskScheduler)
        .with_replay_limit(ReplayLimit::new(NonZeroU64::MIN));
    for (amount, expected_total, expected_position) in [(5, 38, 3), (7, 45, 4)] {
        let command = Add { amount };
        let execution = runtime.execute(&command).into_future();
        assert_send(&execution);
        let result = execution.await.unwrap();

        assert_eq!(result.state.as_ref().total, expected_total);
        assert_eq!(result.stream_position.as_u64(), expected_position);
        let response: ReadSnapshotResponse<CounterPayload> = store
            .read_snapshot(ReadSnapshotRequest {
                snapshot_id: "counter-1",
            })
            .await
            .unwrap();
        let snapshot = response.snapshot.unwrap();
        assert_eq!(snapshot.position, result.stream_position);
        assert_eq!(&snapshot.payload, result.state.as_ref());

        let returned_payload: CounterPayload = result.state.into();
        assert_eq!(returned_payload.total, expected_total);
    }
}

async fn store_with_invalid_snapshot() -> InMemoryStore {
    let store = InMemoryStore::new();
    store
        .append_stream(AppendStreamRequest {
            stream_id: "counter-1",
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![stored_event(1, 20)],
        })
        .await
        .unwrap();
    store
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: "counter-1",
            snapshot: Snapshot::new(StreamPosition::try_new(1).unwrap(), CounterPayload { total: 3 }),
        })
        .await
        .unwrap();

    store
}

async fn read_counter_snapshot(store: &InMemoryStore) -> Snapshot<CounterPayload> {
    store
        .read_snapshot(ReadSnapshotRequest {
            snapshot_id: "counter-1",
        })
        .await
        .unwrap()
        .snapshot
        .unwrap()
}

#[tokio::test]
async fn invalid_snapshot_at_stream_head_fails_before_append_and_can_be_rebuilt() {
    let store = store_with_invalid_snapshot().await;
    let command = Add { amount: 5 };
    let execution = || {
        DeciderRuntime::new(&store, Native)
            .with_snapshot(Snapshots::new(&store, SnapshotCadence::EveryEvents(NonZeroU64::MAX)))
            .with_task_runtime(ImmediateSnapshotTaskScheduler)
    };
    assert!(matches!(
        execution().execute(&command).await,
        Err(CommandError::Replay(ReplayError::InvalidSnapshot(InvalidTotalError(3))))
    ));

    let recovered = execution()
        .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
        .execute(&command)
        .await
        .unwrap();
    assert_eq!(recovered.stream_position.as_u64(), 2);
    assert_eq!(recovered.state.as_ref().total, 35);

    let repaired = read_counter_snapshot(&store).await;
    assert_eq!(repaired.position, recovered.stream_position);
    assert_eq!(&repaired.payload, recovered.state.as_ref());
}

#[tokio::test]
async fn never_cadence_allows_recovery_without_repairing_an_invalid_snapshot() {
    let store = store_with_invalid_snapshot().await;
    let before = read_counter_snapshot(&store).await;
    let recovered = DeciderRuntime::new(&store, Native)
        .with_snapshot(Snapshots::new(&store, SnapshotCadence::Never))
        .with_task_runtime(ImmediateSnapshotTaskScheduler)
        .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
        .execute(&Add { amount: 5 })
        .await
        .unwrap();

    assert_eq!(recovered.stream_position.as_u64(), 2);
    assert_eq!(recovered.state.as_ref().total, 35);
    assert_eq!(read_counter_snapshot(&store).await, before);
}

#[tokio::test]
async fn a_failed_append_does_not_repair_an_invalid_snapshot() {
    let store = store_with_invalid_snapshot().await;
    let before = read_counter_snapshot(&store).await;
    store
        .append_stream(AppendStreamRequest {
            stream_id: "counter-1",
            stream_write_precondition: StreamWritePrecondition::At(before.position),
            events: vec![stored_event(2, 3)],
        })
        .await
        .unwrap();

    let result = DeciderRuntime::new(&store, Native)
        .with_snapshot(Snapshots::new(&store, SnapshotCadence::every_events(1)))
        .with_task_runtime(ImmediateSnapshotTaskScheduler)
        .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
        .execute(&Add { amount: 5 })
        .with_expected_revision(before.position)
        .await;
    assert!(matches!(
        result,
        Err(CommandError::Store(StoreError::Append(
            StreamAppendError::WriteConflict { .. }
        )))
    ));
    assert_eq!(read_counter_snapshot(&store).await, before);
}
