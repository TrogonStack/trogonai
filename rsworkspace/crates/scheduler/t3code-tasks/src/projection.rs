//! The task read model. One row per task holds its folded state and the stream
//! position it reaches, which makes it both the query answer and the snapshot
//! commands replay from. Every row can be rebuilt from the events.

use std::collections::BTreeMap;
use std::convert::Infallible;

use async_nats::jetstream::{
    kv,
    stream::{self, LastRawMessageErrorKind},
};
use buffa::{Message as _, MessageField};
use futures::TryStreamExt as _;
use trogon_decider::Evolve as _;
use trogon_decider_nats::{read_stream_range, read_subject_stream_bounded, record_stream_message};
use trogon_decider_runtime::{
    CommandPrincipal, EventData, EventDecode, ReadSnapshotRequest, ReadSnapshotResponse, Snapshot, SnapshotRead,
    SnapshotWrite, StreamEvent, StreamPosition, WriteSnapshotRequest, WriteSnapshotResponse,
};
use trogonai_t3code_tasks_proto::projections_v1alpha1::{TaskProjection, task_projection::AcceptedCommand};
use trogonai_t3code_tasks_proto::{TaskEventCase, state_v1alpha1, v1alpha1};

use crate::commands::domain::{ObjectIdError, TaskId, TaskStreamId, TaskStreamIdError, owner_row_prefix};
use crate::commands::state::TaskStateView;
use crate::constants::{
    ACCEPTED_COMMANDS, CHECKPOINT_INTERVAL, CHECKPOINT_KEY, FINGERPRINT_HEADER, PROJECTION_CAS_ATTEMPTS, REPLAY_BATCH,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum ProjectionError {
    #[error("task read model is unavailable: {0}")]
    Storage(#[source] BoxError),
    #[error("recorded task history cannot be replayed: {0}")]
    History(#[source] BoxError),
    #[error("task row kept changing while it was updated")]
    Contended,
}

fn storage(error: impl std::error::Error + Send + Sync + 'static) -> ProjectionError {
    ProjectionError::Storage(Box::new(error))
}

fn history(error: impl std::error::Error + Send + Sync + 'static) -> ProjectionError {
    ProjectionError::History(Box::new(error))
}

/// The task id every event of the stream carries.
pub(crate) fn event_task_id(event: &v1alpha1::TaskEvent) -> Option<&str> {
    Some(match event.event.as_ref()? {
        TaskEventCase::TaskCreated(event) => &event.identity.id,
        TaskEventCase::TaskUpdated(event) => &event.task_id,
        TaskEventCase::TaskEnabled(event) => &event.task_id,
        TaskEventCase::TaskDisabled(event) => &event.task_id,
        TaskEventCase::TaskRemoved(event) => &event.task_id,
        TaskEventCase::TaskThreadBound(event) => &event.task_id,
        TaskEventCase::TaskRunStarted(event) => &event.task_id,
        TaskEventCase::TaskRunFinished(event) => &event.task_id,
        TaskEventCase::TaskOccurrenceSkipped(event) => &event.task_id,
        TaskEventCase::TaskTimerStatusRecorded(event) => &event.task_id,
    })
}

/// The state a row holds. A row without one is a task with no history.
pub(crate) fn row_state(row: TaskProjection) -> Result<TaskStateView, ProjectionError> {
    TaskStateView::try_from(row.state.into_option().unwrap_or_default()).map_err(history)
}

#[derive(Debug, thiserror::Error)]
pub enum EventKeyError {
    #[error(transparent)]
    Payload(#[from] trogonai_t3code_tasks_proto::TaskEventPayloadError),
    #[error("event is not a task event")]
    Foreign,
    #[error(transparent)]
    Id(#[from] ObjectIdError),
    #[error(transparent)]
    Key(#[from] TaskStreamIdError),
}

/// Decodes a recorded event and names the task it belongs to.
pub(crate) fn decode_recorded(
    subject: &str,
    event_type: &str,
    payload: &[u8],
) -> Result<(TaskStreamId, v1alpha1::TaskEvent), EventKeyError> {
    let Some(event) = <v1alpha1::TaskEvent as EventDecode>::decode(EventData::new(event_type, payload))? else {
        return Err(EventKeyError::Foreign);
    };
    let task = TaskId::parse(event_task_id(&event).ok_or(EventKeyError::Foreign)?)?;
    Ok((TaskStreamId::from_event(subject, task)?, event))
}

#[derive(Clone)]
pub struct Tasks {
    rows: kv::Store,
    events: stream::Stream,
}

impl Tasks {
    pub fn new(rows: kv::Store, events: stream::Stream) -> Self {
        Self { rows, events }
    }

    /// Folds every recorded event into the task's row and returns it. A task
    /// with no history has revision 0.
    pub async fn refresh(&self, key: &TaskStreamId) -> Result<TaskProjection, ProjectionError> {
        let subject = key.event_subject();
        let row_key = key.row_key();
        let mut conflicts = 0;
        while conflicts < PROJECTION_CAS_ATTEMPTS {
            let entry = self.rows.entry(row_key.as_str()).await.map_err(storage)?;
            let stored = entry.as_ref().map(|entry| entry.revision);
            // An unreadable row is rebuilt from the events.
            let mut row = entry
                .filter(|entry| entry.operation == kv::Operation::Put)
                .and_then(|entry| TaskProjection::decode_from_slice(&entry.value).ok())
                .unwrap_or_default();
            let tail = match self.events.get_last_raw_message_by_subject(&subject).await {
                Ok(message) => message.sequence,
                Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => return Ok(row),
                Err(error) => return Err(storage(error)),
            };
            if row.revision >= tail {
                return Ok(row);
            }
            let events =
                read_subject_stream_bounded(&self.events, &subject, &subject, row.revision + 1, tail, REPLAY_BATCH)
                    .await
                    .map_err(storage)?;
            let mut state = TaskStateView::try_from(row.state.take().unwrap_or_default()).map_err(history)?;
            for event in events {
                state = fold(&mut row, state, &event)?;
            }
            row.state = MessageField::some(state.into());
            let bytes = row.encode_to_vec().into();
            let written = match stored {
                Some(revision) => self
                    .rows
                    .update(row_key.as_str(), bytes, revision)
                    .await
                    .map(drop)
                    .map_err(drop),
                None => self.rows.create(row_key.as_str(), bytes).await.map(drop).map_err(drop),
            };
            if written.is_err() {
                conflicts += 1;
            } else if row.revision >= tail {
                return Ok(row);
            }
        }
        Err(ProjectionError::Contended)
    }

    /// Every present task of one owner. An unreadable row is skipped so it
    /// cannot hide the others.
    pub async fn list(
        &self,
        owner: &CommandPrincipal,
    ) -> Result<Vec<(TaskStreamId, TaskStateView, u64)>, ProjectionError> {
        let prefix = owner_row_prefix(owner);
        let mut keys: Vec<String> = self
            .rows
            .keys()
            .await
            .map_err(storage)?
            .try_collect()
            .await
            .map_err(storage)?;
        keys.retain(|key| key.starts_with(&prefix));
        keys.sort_unstable();
        let mut rows = Vec::with_capacity(keys.len());
        for row_key in keys {
            let Some(bytes) = self.rows.get(row_key.as_str()).await.map_err(storage)? else {
                continue;
            };
            let row = match TaskProjection::decode_from_slice(&bytes) {
                Ok(row) => row,
                Err(error) => {
                    tracing::warn!(%error, row = %row_key, "skipping unreadable task row during list");
                    continue;
                }
            };
            let revision = row.revision;
            let state = match row_state(row) {
                Ok(state) => state,
                Err(error) => {
                    tracing::warn!(%error, row = %row_key, "skipping invalid task state during list");
                    continue;
                }
            };
            if !state.is_present() {
                continue;
            }
            match TaskId::parse(&state.identity.id) {
                Ok(task) => rows.push((TaskStreamId::new(owner.clone(), task), state, revision)),
                Err(error) => tracing::warn!(%error, row = %row_key, "skipping task row with an invalid id"),
            }
        }
        Ok(rows)
    }

    /// Reads the event recorded at `position`, for answering a retried command.
    pub(crate) async fn recorded(&self, key: &TaskStreamId, position: u64) -> Result<StreamEvent, ProjectionError> {
        let message = self.events.get_raw_message(position).await.map_err(storage)?;
        record_stream_message(message, key.event_subject()).map_err(storage)
    }

    /// Projects whatever was recorded while no process was running, saving
    /// progress after each batch.
    pub async fn catch_up(&self) -> Result<(), ProjectionError> {
        let tail = self.events.get_info().await.map_err(storage)?.state.last_sequence;
        let mut projected = self.checkpoint().await?;
        while projected < tail {
            let until = tail.min(projected + REPLAY_BATCH);
            let events = read_stream_range(&self.events, projected + 1, until)
                .await
                .map_err(storage)?;
            let mut keys = BTreeMap::new();
            for event in events {
                match decode_recorded(&event.stream_id, &event.event.r#type, &event.event.content) {
                    Ok((key, _)) => drop(keys.insert(event.stream_id, key)),
                    Err(error) => tracing::error!(%error, subject = %event.stream_id, "skipping unreadable task event"),
                }
            }
            for key in keys.values() {
                match self.refresh(key).await {
                    Ok(_) => {}
                    // One task with an unreadable history must not stop the others.
                    Err(error @ ProjectionError::History(_)) => {
                        tracing::error!(%error, task = %key, "skipping task with an unreadable history");
                    }
                    Err(error) => return Err(error),
                }
            }
            self.rows
                .put(CHECKPOINT_KEY, until.to_string().into())
                .await
                .map_err(storage)?;
            projected = until;
        }
        Ok(())
    }

    /// Keeps the checkpoint close to the tail, so a restart has little to replay.
    pub async fn keep_caught_up(&self) -> Infallible {
        loop {
            tokio::time::sleep(CHECKPOINT_INTERVAL).await;
            if let Err(error) = self.catch_up().await {
                tracing::warn!(%error, "could not advance the task read model checkpoint");
            }
        }
    }

    /// Kept in the row bucket, so deleting the bucket also restarts the rebuild.
    async fn checkpoint(&self) -> Result<u64, ProjectionError> {
        Ok(self
            .rows
            .get(CHECKPOINT_KEY)
            .await
            .map_err(storage)?
            .and_then(|bytes| std::str::from_utf8(&bytes).ok()?.parse().ok())
            .unwrap_or_default())
    }
}

fn fold(row: &mut TaskProjection, state: TaskStateView, event: &StreamEvent) -> Result<TaskStateView, ProjectionError> {
    let (_, decoded) = decode_recorded(&event.stream_id, &event.event.r#type, &event.event.content).map_err(history)?;
    let state = state.evolve(&decoded).map_err(history)?;
    row.revision = event.stream_position.as_u64();
    if let Some(fingerprint) = event.event.headers.get_str(FINGERPRINT_HEADER) {
        row.accepted.push(AcceptedCommand {
            event_id: event.event.id.to_string(),
            fingerprint: fingerprint.to_owned(),
            stream_position: row.revision,
        });
        let excess = row.accepted.len().saturating_sub(ACCEPTED_COMMANDS);
        row.accepted.drain(..excess);
    }
    Ok(state)
}

impl SnapshotRead<state_v1alpha1::TaskState, TaskStreamId> for Tasks {
    type Error = ProjectionError;

    async fn read_snapshot(
        &self,
        request: ReadSnapshotRequest<'_, TaskStreamId>,
    ) -> Result<ReadSnapshotResponse<state_v1alpha1::TaskState>, Self::Error> {
        let row = self.refresh(request.snapshot_id).await?;
        let snapshot = StreamPosition::try_new(row.revision)
            .ok()
            .zip(row.state.into_option())
            .map(|(position, state)| Snapshot::new(position, state));
        Ok(ReadSnapshotResponse { snapshot })
    }
}

/// Rows are written by [`Tasks::refresh`] alone.
impl SnapshotWrite<state_v1alpha1::TaskState, TaskStreamId> for Tasks {
    type Error = ProjectionError;

    async fn write_snapshot(
        &self,
        _request: WriteSnapshotRequest<'_, state_v1alpha1::TaskState, TaskStreamId>,
    ) -> Result<WriteSnapshotResponse, Self::Error> {
        Ok(WriteSnapshotResponse)
    }
}
