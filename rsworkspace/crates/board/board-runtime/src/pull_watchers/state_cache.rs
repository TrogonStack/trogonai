//! In-memory folded pull watcher journal states, used as decider snapshots.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use board_domain::pull_watcher::PullWatcherState;
use trogon_decider_runtime::{
    ReadSnapshotRequest, ReadSnapshotResponse, Snapshot, SnapshotRead, SnapshotWrite, StreamPosition,
    WriteSnapshotRequest, WriteSnapshotResponse,
};

/// Folded journal states kept in memory, keyed by subject.
#[derive(Clone, Default)]
pub(super) struct StateCache {
    states: Arc<Mutex<BTreeMap<String, (u64, Arc<PullWatcherState>)>>>,
}

impl StateCache {
    pub(super) fn get(&self, subject: &str) -> Option<(u64, Arc<PullWatcherState>)> {
        self.states
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(subject)
            .cloned()
    }

    pub(super) fn put(&self, subject: &str, revision: u64, state: Arc<PullWatcherState>) {
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        if states.get(subject).is_none_or(|(current, _)| *current <= revision) {
            states.insert(subject.to_owned(), (revision, state));
        }
    }
}

impl SnapshotRead<PullWatcherState, str> for StateCache {
    type Error = std::convert::Infallible;

    async fn read_snapshot(
        &self,
        request: ReadSnapshotRequest<'_, str>,
    ) -> Result<ReadSnapshotResponse<PullWatcherState>, Self::Error> {
        let snapshot = self.get(request.snapshot_id).and_then(|(revision, state)| {
            StreamPosition::try_new(revision)
                .ok()
                .map(|position| Snapshot::new(position, (*state).clone()))
        });
        Ok(ReadSnapshotResponse { snapshot })
    }
}

impl SnapshotWrite<PullWatcherState, str> for StateCache {
    type Error = std::convert::Infallible;

    async fn write_snapshot(
        &self,
        request: WriteSnapshotRequest<'_, PullWatcherState, str>,
    ) -> Result<WriteSnapshotResponse, Self::Error> {
        self.put(
            request.snapshot_id,
            request.snapshot.position.as_u64(),
            Arc::new(request.snapshot.payload.clone()),
        );
        Ok(WriteSnapshotResponse)
    }
}
