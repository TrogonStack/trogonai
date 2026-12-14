use std::{path::PathBuf, time::Duration};

use serde_json::{Value, json};
use tokio::sync::Notify;
use trogon_decider_runtime::{
    AppendStreamRequest, AppendStreamResponse, CommandError, CommandExecution, ReadFrom, ReadSnapshotRequest,
    ReadSnapshotResponse, ReadStreamRequest, ReadStreamResponse, Snapshot, SnapshotRead, SnapshotWrite, StreamAppend,
    StreamPosition, StreamRead, StreamWritePrecondition, TokioSnapshotTaskScheduler, WriteSnapshotRequest,
};
use trogon_scheduler::{
    RemoveSchedule, ResumeSchedule, ResumeScheduleError, ScheduleEventCase, SchedulerError,
    commands::domain::{ScheduleEventStatus, ScheduleId},
    connect_store, state_v1,
    store::EventStore,
    v1,
};

use trogon_std::env::{ReadEnv, SystemEnv};

use super::{base_schedule, nats_support};

#[derive(Default)]
struct AppendGate {
    ready: Notify,
    release: Notify,
}

enum Attempt<'a> {
    Leading,
    Competing(&'a AppendGate),
    Recovering(StreamPosition),
}

struct ObservedStore<'a> {
    store: &'a EventStore,
    attempt: Attempt<'a>,
    expected: StreamPosition,
}

impl StreamRead<ScheduleId> for ObservedStore<'_> {
    type Error = SchedulerError;

    async fn read_stream(&self, request: ReadStreamRequest<'_, ScheduleId>) -> Result<ReadStreamResponse, Self::Error> {
        if let Attempt::Recovering(position) = self.attempt {
            assert_eq!(request.from, ReadFrom::after(position).unwrap());
        }
        self.store.read_stream(request).await
    }
}

impl StreamAppend<ScheduleId> for ObservedStore<'_> {
    type Error = SchedulerError;

    async fn append_stream(
        &self,
        request: AppendStreamRequest<'_, ScheduleId>,
    ) -> Result<AppendStreamResponse, Self::Error> {
        // Both decisions must use the paused revision. Hold the loser after encoding.
        assert_eq!(
            request.stream_write_precondition,
            StreamWritePrecondition::At(self.expected)
        );
        if let Attempt::Competing(gate) = self.attempt {
            gate.ready.notify_one();
            gate.release.notified().await;
        }
        self.store.append_stream(request).await
    }
}

#[derive(Clone, Copy)]
enum Winner {
    Remove,
    Resume,
}

impl Winner {
    fn writers(self) -> (&'static str, &'static str) {
        match self {
            Self::Remove => ("remove", "resume"),
            Self::Resume => ("resume", "remove"),
        }
    }
}

#[derive(Default)]
struct Trace(Vec<String>);

impl Trace {
    fn observe(&mut self, state: Value) {
        self.0.push(json!({"state": state}).to_string());
    }

    fn save(self, winner: &str) {
        if let Some(directory) = SystemEnv.var_os("TROGONAI_SCHEDULER_APPEND_TRACES") {
            let path = PathBuf::from(directory).join(format!("{winner}.jsonl"));
            std::fs::write(path, self.0.join("\n") + "\n").unwrap();
        }
    }
}

#[tokio::test]
async fn removal_fences_stale_resume_and_replay_rejects_it() {
    race(Winner::Remove).await;
}

#[tokio::test]
async fn resume_fences_stale_removal_and_fresh_removal_succeeds() {
    race(Winner::Resume).await;
}

async fn race(winner: Winner) {
    let (server, client) = nats_support::start().await;
    let first = connect_store(client.clone()).await.unwrap().event_store;
    let second = connect_store(server.client().await).await.unwrap().event_store;
    let mut create = base_schedule("lifecycle");
    create.status = ScheduleEventStatus::Paused;
    let id = &create.id;
    let paused = CommandExecution::new(&first, &create).execute().await.unwrap();
    let position = paused.stream_position;
    let payload: state_v1::State = paused.state.into();
    first
        .write_snapshot(WriteSnapshotRequest {
            snapshot_id: id,
            snapshot: Snapshot::new(position, payload.clone()),
        })
        .await
        .unwrap();

    // A different subject advances the global sequence without changing this schedule.
    let unrelated = CommandExecution::new(&first, &base_schedule("second"))
        .execute()
        .await
        .unwrap();
    assert!(unrelated.stream_position > position);
    let remove = RemoveSchedule::new(id.clone());
    let resume = ResumeSchedule::new(id.clone());
    let mut trace = Trace::default();
    trace.observe(json!({"history": []}));
    let committed = contend(winner, &first, &second, &remove, &resume, position, &mut trace).await;
    assert!(committed > unrelated.stream_position);

    // The retry starts from a persisted snapshot that predates the winning command.
    let reopened = connect_store(client).await.unwrap().event_store;
    let snapshot: ReadSnapshotResponse<state_v1::State> = reopened
        .read_snapshot(ReadSnapshotRequest { snapshot_id: id })
        .await
        .unwrap();
    let snapshot = snapshot.snapshot.unwrap();
    assert_eq!(snapshot.position, position);
    assert_eq!(snapshot.payload, payload);
    let recovery = ObservedStore {
        store: &reopened,
        attempt: Attempt::Recovering(position),
        expected: committed,
    };
    let (final_position, outcome) = match winner {
        Winner::Remove => {
            let retry = CommandExecution::new(&recovery, &resume)
                .with_snapshot(&reopened)
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .execute_observed()
                .await;
            assert_eq!(retry.observed, Some(committed));
            assert!(matches!(
                retry.result,
                Err(CommandError::Decide(ResumeScheduleError::ScheduleDeleted { id: deleted })) if &deleted == id
            ));
            (committed, "rejected")
        }
        Winner::Resume => {
            let retry = CommandExecution::new(&recovery, &remove)
                .with_snapshot(&reopened)
                .with_task_runtime(TokioSnapshotTaskScheduler)
                .execute_observed()
                .await;
            assert_eq!(retry.observed, Some(committed));
            let removed = retry.result.unwrap();
            assert!(removed.stream_position > committed);
            (removed.stream_position, "committed")
        }
    };
    let history = assert_history(&reopened, id, position, committed, final_position).await;
    let (first, retry) = winner.writers();
    trace.observe(json!({
        "phase": {(first): "committed", (retry): outcome},
        "seen": {(first): 0, (retry): 1},
        "history": history,
    }));
    trace.save(first);
}

async fn contend(
    winner: Winner,
    first: &EventStore,
    second: &EventStore,
    remove: &RemoveSchedule,
    resume: &ResumeSchedule,
    position: StreamPosition,
    trace: &mut Trace,
) -> StreamPosition {
    let gate = AppendGate::default();
    let leading = ObservedStore {
        store: first,
        attempt: Attempt::Leading,
        expected: position,
    };
    let held = ObservedStore {
        store: second,
        attempt: Attempt::Competing(&gate),
        expected: position,
    };
    let (leader, stale) = winner.writers();
    let winning = async {
        gate.ready.notified().await;
        trace.observe(json!({"phase": {(leader): "read", (stale): "append"}}));
        let (observed, committed) = match winner {
            Winner::Remove => {
                let result = CommandExecution::new(&leading, remove).execute_observed().await;
                (result.observed, result.result.unwrap().stream_position)
            }
            Winner::Resume => {
                let result = CommandExecution::new(&leading, resume).execute_observed().await;
                (result.observed, result.result.unwrap().stream_position)
            }
        };
        assert_eq!(observed, Some(position));
        trace.observe(json!({"phase": {(leader): "committed", (stale): "append"}}));
        gate.release.notify_one();
        committed
    };
    let losing = async {
        match winner {
            Winner::Remove => match CommandExecution::new(&held, resume).execute().await {
                Err(CommandError::Append(error)) => error,
                other => panic!("expected a failed resume append, got {other:?}"),
            },
            Winner::Resume => match CommandExecution::new(&held, remove).execute().await {
                Err(CommandError::Append(error)) => error,
                other => panic!("expected a failed removal append, got {other:?}"),
            },
        }
    };
    let (committed, conflict) = tokio::time::timeout(Duration::from_secs(15), async { tokio::join!(winning, losing) })
        .await
        .expect("both writers must settle");
    assert!(
        matches!(
            conflict,
            SchedulerError::OptimisticConcurrencyConflict {
                id: ref stream, expected: StreamWritePrecondition::At(expected), current_position: Some(current)
            } if stream == &remove.id.to_string() && expected == position && current == committed
        ),
        "unexpected conflict: {conflict:?}"
    );
    trace.observe(json!({"phase": {(leader): "committed", (stale): "conflict"}, "conflicts": [stale]}));

    committed
}

async fn assert_history(
    store: &EventStore,
    id: &ScheduleId,
    paused: StreamPosition,
    committed: StreamPosition,
    final_position: StreamPosition,
) -> Vec<Value> {
    let stream = store
        .read_stream(ReadStreamRequest {
            stream_id: id,
            from: ReadFrom::Beginning,
        })
        .await
        .unwrap();
    assert_eq!(stream.current_position, Some(final_position));
    let events = stream
        .events
        .iter()
        .map(|event| {
            let decoded = event.decode::<v1::ScheduleEvent>().unwrap().into_decoded().unwrap();
            (event.stream_position, decoded.event.unwrap())
        })
        .collect::<Vec<_>>();
    let (created, rest) = events.split_first().unwrap();
    assert_eq!(created.0, paused);
    assert!(matches!(created.1, ScheduleEventCase::ScheduleCreated(_)));
    if committed == final_position {
        assert!(
            matches!(rest, [(p, ScheduleEventCase::ScheduleRemoved(e))] if *p == committed && e.schedule_id == id.to_string())
        );
    } else {
        assert!(
            matches!(rest, [(p, ScheduleEventCase::ScheduleResumed(r)), (q, ScheduleEventCase::ScheduleRemoved(e))]
            if *p == committed && *q == final_position && r.schedule_id == id.to_string() && e.schedule_id == id.to_string())
        );
    }
    rest.iter()
        .map(|(position, event)| {
            let op = match event {
                ScheduleEventCase::ScheduleRemoved(_) => "remove",
                ScheduleEventCase::ScheduleResumed(_) => "resume",
                other => panic!("unexpected event: {other:?}"),
            };
            // The model uses the observed prefix length, not the broker's global sequence.
            json!({"op": op, "expected": usize::from(*position != committed)})
        })
        .collect()
}
