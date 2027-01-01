use std::io;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use async_nats::jetstream::kv;
use trogon_decider::{SnapshotRestoreError, StateSnapshot};
use trogon_decider_runtime::{
    DeciderRuntime, DiscardAndReplaySnapshotFailure, Native, ReadFrom, ReadSnapshotRequest, ReadSnapshotResponse,
    ReplayChunkSize, Snapshot, SnapshotCadence, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotRead,
    SnapshotType, SnapshotWrite, Snapshots, StreamPosition, TokioSnapshotTaskScheduler, WriteSnapshotRequest,
    WriteSnapshotResponse,
    snapshot::{EncodedSnapshot, decode_snapshot},
};

use crate::Store;

mod constants;
pub(super) use constants::PAGE;

pub(super) type SnapshotRuntime<'a, E, S> = DeciderRuntime<
    &'a E,
    Native,
    Snapshots<'a, S, SnapshotCadence, TokioSnapshotTaskScheduler, DiscardAndReplaySnapshotFailure>,
>;

fn snapshot_runtime<'a, E, S>(events: &'a E, snapshots: &'a S) -> SnapshotRuntime<'a, E, S> {
    DeciderRuntime::new(events, Native)
        .with_snapshot(Snapshots::new(snapshots, constants::SNAPSHOT_CADENCE))
        .with_task_runtime(TokioSnapshotTaskScheduler)
        .with_snapshot_failure_policy(DiscardAndReplaySnapshotFailure)
}

pub(super) fn paged_runtime<'a, E, S>(events: &'a E, snapshots: &'a S) -> SnapshotRuntime<'a, E, S> {
    snapshot_runtime(events, snapshots).with_replay_chunk_size(ReplayChunkSize::new(PAGE))
}

pub(super) fn tenant_runtime<S>(store: &S) -> SnapshotRuntime<'_, S, S> {
    snapshot_runtime(store, store).with_conflict_retry(constants::TENANT_RETRIES)
}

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
    pub(super) fn runtime<'a, E>(&'a self, adapter: &'a E) -> SnapshotRuntime<'a, E, Self> {
        paged_runtime(adapter, self)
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
        let entry = self.bucket.entry(self.key(id)).await.map_err(io::Error::other)?;
        self.observed
            .store(entry.as_ref().map_or(0, |e| e.revision), Ordering::Relaxed);
        let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) else {
            return Ok(None);
        };
        let encoded = EncodedSnapshot::from_bytes(&entry.value).map_err(io::Error::other)?;
        let snapshot = decode_snapshot::<P>(encoded).map_err(io::Error::other)?;
        ReadFrom::after(snapshot.position).map_err(io::Error::other)?;
        Ok(Some(snapshot))
    }

    pub(super) async fn load<S>(&self, id: &str) -> io::Result<Option<Snapshot<S>>>
    where
        S: StateSnapshot,
        SnapshotRestoreError<S>: std::error::Error + Send + Sync + 'static,
        S::Payload: SnapshotPayloadDecode + SnapshotType,
        <S::Payload as SnapshotPayloadDecode>::Error: std::error::Error + Send + Sync + 'static,
        <S::Payload as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        self.load_payload::<S::Payload>(id)
            .await?
            .map(|snapshot| {
                S::try_from(snapshot.payload)
                    .map(|state| Snapshot::new(snapshot.position, state))
                    .map_err(io::Error::other)
            })
            .transpose()
    }

    async fn write_payload<P>(&self, id: &str, position: StreamPosition, payload: &P) -> io::Result<()>
    where
        P: SnapshotPayloadEncode + SnapshotType,
        <P as SnapshotPayloadEncode>::Error: std::error::Error + Send + Sync + 'static,
        <P as SnapshotType>::Error: std::error::Error + Send + Sync + 'static,
    {
        let snapshot_type = P::snapshot_type().map_err(io::Error::other)?;
        let payload = payload.encode().map_err(io::Error::other)?;
        let value = EncodedSnapshot::new(snapshot_type.as_str(), position, payload)
            .into_bytes()
            .map_err(io::Error::other)?;
        if value.len() <= 512 * 1024 {
            self.bucket
                .update(self.key(id), value.into(), self.observed.load(Ordering::Relaxed))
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
