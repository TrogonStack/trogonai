//! Process managers of the board reactors. Each reactor keeps one stream per board in its own
//! JetStream stream, where it records the command it decided for a step before running it and
//! the outcome after. A reactor that crashes in between resumes the recorded command from the
//! stream instead of deciding anew, so it never issues a different command for a decided step.
//! Every command a reactor runs is idempotent, so a resumed or concurrently resumed command lands
//! once.

use anyhow::{Result, ensure};
use async_nats::jetstream;
use board_domain::reactor::{
    FailStep, IssueCommand, Lane, Pending, ReactorDecideError, ReactorState, Retry, SettleStep, StepOutcome,
    v1::ReactorEvent,
};
use std::sync::Arc;
use trogon_decider::{Decider, Evolve};
use trogon_decider_nats::ensure_stream;
use trogon_decider_runtime::{
    CommandError, ConflictRetryLimit, EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamPosition, StreamRead,
};

use crate::{
    Store,
    keyed_streams::{KeyedHandles, KeyedStreams},
    snapshot::PAGE,
};

mod constants;
mod fault_point;
#[cfg(test)]
pub(crate) mod fault_test_hook;
#[cfg(test)]
mod size_tests;
#[cfg(test)]
mod tests;

use constants::{CONFLICT_RETRIES, SCOPE, SNAPSHOTS, STREAM, SUBJECTS};
pub(crate) use fault_point::FaultPoint;

/// The reactors that run as process managers.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ReactorKind {
    Schedules,
    Watchers,
    AttachmentImports,
}

impl ReactorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Schedules => "schedules",
            Self::Watchers => "watchers",
            Self::AttachmentImports => "attachment_imports",
        }
    }
}

/// Stops a step at `point` when a test installed a fault there. A no-op outside tests.
pub(crate) async fn fault(board: &str, point: FaultPoint) -> Result<()> {
    #[cfg(test)]
    fault_test_hook::reach(board, point).await?;
    let _ = (board, point);
    Ok(())
}

/// One reactor's process manager over every board.
#[derive(Clone)]
pub(crate) struct ProcessManager {
    store: Store,
    streams: KeyedStreams,
    kind: ReactorKind,
}

impl ProcessManager {
    pub(crate) async fn open(store: &Store, kind: ReactorKind) -> Result<Self> {
        let stream = ensure_stream(
            &store.js,
            jetstream::stream::Config {
                name: STREAM.into(),
                subjects: vec![SUBJECTS.into()],
                allow_atomic_publish: true,
                ..Default::default()
            },
        )
        .await?;
        Ok(Self {
            store: store.clone(),
            streams: KeyedStreams::new(
                Arc::new(KeyedHandles {
                    js: store.js.clone(),
                    stream,
                    snapshots: store.snapshots.clone(),
                }),
                SCOPE,
            ),
            kind,
        })
    }

    fn key(&self, board: &str) -> Result<String> {
        crate::board_id(board)?;
        Ok(format!("{board}.{}", self.kind.as_str()))
    }

    /// Where one lane stands, rebuilt from the board's reactor stream.
    pub(crate) async fn lane(&self, board: &str, lane: &str) -> Result<Lane> {
        Ok(self.state(board).await?.lane(lane))
    }

    async fn state(&self, board: &str) -> Result<ReactorState> {
        let key = self.key(board)?;
        let adapter = self.streams.store()?;
        let snapshots = self.store.snapshot(SNAPSHOTS);
        let cached = snapshots.load::<ReactorState>(&key).await;
        let rebuild_snapshot = cached.is_err();
        let (mut position, mut state) = cached
            .ok()
            .flatten()
            .map(|snapshot| (snapshot.position.as_u64(), snapshot.payload))
            .unwrap_or_default();
        let mut processed = 0;
        let mut head = None;
        loop {
            let from = if position == 0 {
                ReadFrom::Beginning
            } else {
                ReadFrom::after(StreamPosition::try_new(position)?)?
            };
            let page =
                Box::pin(adapter.read_stream_bounded(ReadStreamRequest { stream_id: &key, from }, PAGE.get())).await?;
            let end = *head.get_or_insert_with(|| page.current_position.map_or(0, |p| p.as_u64()));
            if position > end {
                // A restored stream can predate a rebuildable snapshot.
                state = ReactorState::default();
                position = 0;
                continue;
            }
            if position == end {
                break;
            }
            let previous = position;
            for event in page.events {
                if event.stream_position.as_u64() > end {
                    break;
                }
                let EventDecodeOutcome::Decoded(decoded) = event.decode::<ReactorEvent>()? else {
                    anyhow::bail!("unexpected event type in reactor stream");
                };
                state = state.evolve(&decoded)?;
                position = event.stream_position.as_u64();
                processed += 1;
            }
            ensure!(position > previous, "reactor history is incomplete");
            if position == end {
                break;
            }
        }
        if processed >= PAGE.get() || (rebuild_snapshot && processed > 0) {
            let _ = snapshots.save(&key, position, &state).await;
        }
        Ok(state)
    }

    /// Runs one decider on the board's reactor stream. Lane rejections come back in the inner
    /// result.
    async fn execute<C>(&self, command: &C) -> Result<Result<(), ReactorDecideError>>
    where
        C: Decider<StreamId = str, State = ReactorState, Event = ReactorEvent, DecideError = ReactorDecideError> + Sync,
    {
        let adapter = self.streams.store()?;
        let snapshots = self.store.snapshot(SNAPSHOTS);
        let execution = snapshots
            .command(&adapter, command)
            .with_conflict_retry(ConflictRetryLimit::try_new(CONFLICT_RETRIES)?);
        match Box::pin(execution.execute()).await {
            Ok(_) => Ok(Ok(())),
            Err(CommandError::Decide(error)) => Ok(Err(error)),
            Err(error) => Err(error.into()),
        }
    }

    /// Records `pending` for `lane` before the reactor runs it. `after` is the step the lane
    /// stood on when the reactor observed this one. A command already pending is replaced only
    /// when `replaces` names its attempt, as of `now_ms`.
    pub(crate) async fn issue(
        &self,
        board: &str,
        lane: &str,
        after: Option<&str>,
        pending: Pending,
        replaces: Option<&str>,
        now_ms: u64,
    ) -> Result<Result<(), ReactorDecideError>> {
        self.execute(&IssueCommand {
            stream: self.key(board)?,
            lane: lane.to_owned(),
            after: after.map(str::to_owned),
            pending,
            replaces: replaces.map(str::to_owned),
            now_ms,
        })
        .await
    }

    /// Records how `lane` finished `step`. `attempt` is the attempt that holds the pending
    /// command, or `None` for a step the lane skips without one.
    pub(crate) async fn settle(
        &self,
        board: &str,
        lane: &str,
        after: Option<&str>,
        step: &str,
        outcome: StepOutcome,
        attempt: Option<&str>,
    ) -> Result<Result<(), ReactorDecideError>> {
        self.execute(&SettleStep {
            stream: self.key(board)?,
            lane: lane.to_owned(),
            after: after.map(str::to_owned),
            step: step.to_owned(),
            outcome,
            attempt: attempt.map(str::to_owned),
        })
        .await
    }

    /// Records a failed delivery of the attempt that holds it and when `lane` retries it.
    pub(crate) async fn fail(
        &self,
        board: &str,
        lane: &str,
        retry: Retry,
        attempt: &str,
    ) -> Result<Result<(), ReactorDecideError>> {
        self.execute(&FailStep {
            stream: self.key(board)?,
            lane: lane.to_owned(),
            retry,
            attempt: attempt.to_owned(),
        })
        .await
    }

    /// Every event of the board's reactor stream, oldest first.
    #[cfg(test)]
    pub(crate) async fn events(&self, board: &str) -> Result<Vec<ReactorEvent>> {
        let key = self.key(board)?;
        let page = Box::pin(self.streams.store()?.read_stream(ReadStreamRequest {
            stream_id: &key,
            from: ReadFrom::Beginning,
        }))
        .await?;
        page.events
            .iter()
            .map(|event| match event.decode::<ReactorEvent>()? {
                EventDecodeOutcome::Decoded(decoded) => Ok(decoded),
                EventDecodeOutcome::Skipped => anyhow::bail!("unexpected event type in reactor stream"),
            })
            .collect()
    }
}
