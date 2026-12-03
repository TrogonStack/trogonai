use std::io;
use std::num::NonZeroU64;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_nats::jetstream::kv;
use serde::{Serialize, de::DeserializeOwned};
use trogon_decider::Decider;
use trogon_decider_runtime::{
    CommandExecution, DiscardAndReplaySnapshotFailure, FrequencySnapshot, ReadFrom, ReadSnapshotRequest,
    ReadSnapshotResponse, ReplayChunkSize, Snapshot, SnapshotRead, SnapshotWrite, Snapshots, StreamPosition,
    TokioSnapshotTaskScheduler, WriteSnapshotRequest, WriteSnapshotResponse,
};
use trogon_std::UuidV7Generator;

use crate::{Store, aggregate::Aggregate};

pub(super) const PAGE: NonZeroU64 = NonZeroU64::new(64).unwrap();
type CommandSnapshots<'a> =
    Snapshots<'a, AggregateSnapshot, FrequencySnapshot, TokioSnapshotTaskScheduler, DiscardAndReplaySnapshotFailure>;

/// A single load and its possible deferred write share the observed KV revision.
#[derive(Clone)]
pub(super) struct AggregateSnapshot {
    bucket: kv::Store,
    board: String,
    observed: Arc<AtomicU64>,
}

impl Store {
    pub(super) fn snapshot(&self, board: &str) -> AggregateSnapshot {
        AggregateSnapshot {
            bucket: self.snapshots.clone(),
            board: board.to_owned(),
            observed: Arc::default(),
        }
    }
}

impl AggregateSnapshot {
    pub(super) fn command<'a, C: Decider<StreamId = str>>(
        &'a self,
        adapter: &'a Aggregate,
        command: &'a C,
    ) -> CommandExecution<'a, Aggregate, C, CommandSnapshots<'a>, UuidV7Generator> {
        CommandExecution::new(adapter, command)
            .with_snapshot(Snapshots::new(self, FrequencySnapshot::new(PAGE)))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
            .with_replay_chunk_size(ReplayChunkSize::new(PAGE))
    }

    fn key(&self, id: &str) -> String {
        format!("read.v1.{}.{id}", self.board)
    }

    pub(super) async fn load<S: DeserializeOwned>(&self, id: &str) -> io::Result<Option<Snapshot<S>>> {
        let entry = self.bucket.entry(self.key(id)).await.map_err(io::Error::other)?;
        self.observed
            .store(entry.as_ref().map_or(0, |e| e.revision), Ordering::Relaxed);
        let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) else {
            return Ok(None);
        };
        let (position, state): (u64, S) = serde_json::from_slice(&entry.value)?;
        let position = StreamPosition::try_new(position).map_err(io::Error::other)?;
        ReadFrom::after(position).map_err(io::Error::other)?;
        Ok(Some(Snapshot::new(position, state)))
    }

    pub(super) async fn save<S: Serialize>(&self, id: &str, position: u64, state: &S) -> io::Result<()> {
        let value = serde_json::to_vec(&(position, state))?;
        if value.len() <= 512 * 1024 {
            self.bucket
                .update(self.key(id), value.into(), self.observed.load(Ordering::Relaxed))
                .await
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

impl<S: DeserializeOwned> SnapshotRead<S, str> for AggregateSnapshot {
    type Error = io::Error;

    async fn read_snapshot(&self, request: ReadSnapshotRequest<'_, str>) -> io::Result<ReadSnapshotResponse<S>> {
        Ok(ReadSnapshotResponse {
            snapshot: self.load(request.snapshot_id).await?,
        })
    }
}

impl<S: Serialize + Send + Sync> SnapshotWrite<S, str> for AggregateSnapshot {
    type Error = io::Error;

    async fn write_snapshot(&self, request: WriteSnapshotRequest<'_, S, str>) -> io::Result<WriteSnapshotResponse> {
        self.save(
            request.snapshot_id,
            request.snapshot.position.as_u64(),
            &request.snapshot.payload,
        )
        .await?;
        Ok(WriteSnapshotResponse)
    }
}
