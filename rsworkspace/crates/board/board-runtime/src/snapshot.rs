use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_nats::jetstream::kv;
use trogon_decider::{Decider, StateSnapshot};
use trogon_decider_runtime::{
    CommandExecution, DiscardAndReplaySnapshotFailure, FrequencySnapshot, ReadFrom, ReadSnapshotRequest,
    ReadSnapshotResponse, ReplayChunkSize, Snapshot, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotRead,
    SnapshotType, SnapshotWrite, Snapshots, StreamPosition, TokioSnapshotTaskScheduler, WriteSnapshotRequest,
    WriteSnapshotResponse,
    snapshot::{EncodedSnapshot, decode_snapshot},
};
use trogon_std::UuidV7Generator;

use crate::Store;

mod constants;
mod overflow;
pub(super) use constants::PAGE;
pub(super) use overflow::Overflow;
type CommandSnapshots<'a> =
    Snapshots<'a, AggregateSnapshot, FrequencySnapshot, TokioSnapshotTaskScheduler, DiscardAndReplaySnapshotFailure>;

/// A single load and its possible deferred write share the observed KV revision.
#[derive(Clone)]
pub(super) struct AggregateSnapshot {
    bucket: kv::Store,
    overflow: Overflow,
    board: String,
    observed: Arc<AtomicU64>,
}

impl Store {
    pub(super) fn snapshot(&self, board: &str) -> AggregateSnapshot {
        AggregateSnapshot {
            bucket: self.snapshots.clone(),
            overflow: self.overflow.clone(),
            board: board.to_owned(),
            observed: Arc::default(),
        }
    }
}

impl AggregateSnapshot {
    pub(super) fn command<'a, E, C: Decider<StreamId = str>>(
        &'a self,
        adapter: &'a E,
        command: &'a C,
    ) -> CommandExecution<'a, E, C, CommandSnapshots<'a>, UuidV7Generator> {
        CommandExecution::new(adapter, command)
            .with_snapshot(Snapshots::new(self, FrequencySnapshot::new(PAGE)))
            .with_task_runtime(TokioSnapshotTaskScheduler)
            .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
            .with_replay_chunk_size(ReplayChunkSize::new(PAGE))
    }

    fn key(&self, id: &str) -> String {
        format!("read.v1.{}.{id}", self.board)
    }

    async fn load_payload<P>(&self, id: &str) -> io::Result<Option<Snapshot<P>>>
    where
        P: SnapshotPayloadDecode + SnapshotType,
        <P as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
        <P as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        let key = self.key(id);
        let entry = self.bucket.entry(key.as_str()).await.map_err(io::Error::other)?;
        let revision = entry.as_ref().map_or(0, |e| e.revision);
        self.observed.store(revision, Ordering::Relaxed);
        let encoded = if let Some(cached) = self.overflow.get(&key, revision) {
            (*cached).clone()
        } else if let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) {
            EncodedSnapshot::from_bytes(&entry.value).map_err(io::Error::other)?
        } else {
            return Ok(None);
        };
        let snapshot = decode_snapshot::<P>(encoded).map_err(io::Error::other)?;
        ReadFrom::after(snapshot.position).map_err(io::Error::other)?;
        Ok(Some(snapshot))
    }

    pub(super) async fn load<S>(&self, id: &str) -> io::Result<Option<Snapshot<S>>>
    where
        S: StateSnapshot,
        S::Payload: SnapshotPayloadDecode + SnapshotType,
        <S::Payload as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        Ok(self
            .load_payload::<S::Payload>(id)
            .await?
            .map(|snapshot| Snapshot::new(snapshot.position, S::from(snapshot.payload))))
    }

    async fn write_payload<P>(&self, id: &str, position: StreamPosition, payload: &P) -> io::Result<()>
    where
        P: SnapshotPayloadEncode + SnapshotType,
        <P as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
        <P as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        let snapshot_type = P::snapshot_type().map_err(io::Error::other)?;
        let payload = payload.encode().map_err(io::Error::other)?;
        let snapshot = EncodedSnapshot::new(snapshot_type.as_str(), position, payload);
        let key = self.key(id);
        let revision = self.observed.load(Ordering::Relaxed);
        if let Some(value) = self.overflow.stage(&key, revision, snapshot)? {
            self.bucket
                .update(key, value.into(), revision)
                .await
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub(super) async fn save<S>(&self, id: &str, position: u64, state: &S) -> io::Result<()>
    where
        S: StateSnapshot,
        S::Payload: SnapshotPayloadEncode + SnapshotType,
        <S::Payload as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        let position = StreamPosition::try_new(position).map_err(io::Error::other)?;
        self.write_payload(id, position, state.as_ref()).await
    }
}

impl<P> SnapshotRead<P, str> for AggregateSnapshot
where
    P: SnapshotPayloadDecode + SnapshotType,
    <P as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
    <P as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
{
    type Error = io::Error;

    async fn read_snapshot(&self, request: ReadSnapshotRequest<'_, str>) -> io::Result<ReadSnapshotResponse<P>> {
        Ok(ReadSnapshotResponse {
            snapshot: self.load_payload(request.snapshot_id).await?,
        })
    }
}

impl<P> SnapshotWrite<P, str> for AggregateSnapshot
where
    P: SnapshotPayloadEncode + SnapshotType + Send + Sync,
    <P as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
    <P as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
{
    type Error = io::Error;

    async fn write_snapshot(&self, request: WriteSnapshotRequest<'_, P, str>) -> io::Result<WriteSnapshotResponse> {
        self.write_payload(
            request.snapshot_id,
            request.snapshot.position,
            &request.snapshot.payload,
        )
        .await?;
        Ok(WriteSnapshotResponse)
    }
}
