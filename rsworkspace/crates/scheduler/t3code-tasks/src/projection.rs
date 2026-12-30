//! The task read model. One row per task holds its folded state and the stream
//! position it reaches, which makes it both the query answer and the snapshot
//! commands replay from. Every row can be rebuilt from the events.

use async_nats::jetstream::{
    kv,
    stream::{self, LastRawMessageErrorKind},
};
use buffa::{Message as _, MessageField};
use futures::TryStreamExt as _;
use trogon_decider::Evolve as _;
use trogon_decider_nats::projector::{
    CatchUpError, CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector,
};
use trogon_decider_nats::{read_subject_stream, record_stream_message};
use trogon_decider_runtime::{
    CommandPrincipal, EventDecodeOutcome, ReadSnapshotRequest, ReadSnapshotResponse, Snapshot, SnapshotRead,
    SnapshotWrite, StreamEvent, StreamPosition, WriteSnapshotRequest, WriteSnapshotResponse,
};
use trogonai_proto::t3code_tasks::projections_v1alpha1::{TaskProjection, task_projection::AcceptedCommand};
use trogonai_proto::t3code_tasks::{TaskEventCase, state_v1alpha1, v1alpha1};

use crate::commands::domain::{IdError, TaskId, TaskKey, TaskKeyError, owner_row_prefix};
use crate::commands::state::TaskStateView;
use crate::constants::{
    ACCEPTED_COMMANDS, CHECKPOINT_KEY, FINGERPRINT_HEADER, PROJECTION_CAS_ATTEMPTS, PROJECTOR_NAME,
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
        TaskEventCase::TaskCreated(event) => &event.task_id,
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
pub(crate) fn row_state(row: &TaskProjection) -> TaskStateView {
    TaskStateView::from(row.state.as_option().cloned().unwrap_or_default())
}

#[derive(Debug, thiserror::Error)]
pub enum EventKeyError {
    #[error(transparent)]
    Payload(#[from] trogonai_proto::t3code_tasks::TaskEventPayloadError),
    #[error("event is not a task event")]
    Foreign,
    #[error(transparent)]
    Id(#[from] IdError),
    #[error(transparent)]
    Key(#[from] TaskKeyError),
}

/// Decodes a recorded event and names the task it belongs to.
pub(crate) fn decode_recorded(
    subject: &str,
    event_type: &str,
    payload: &[u8],
) -> Result<(TaskKey, v1alpha1::TaskEvent), EventKeyError> {
    use trogon_decider_runtime::{EventData, EventDecode};

    let EventDecodeOutcome::Decoded(event) =
        <v1alpha1::TaskEvent as EventDecode>::decode(EventData::new(event_type, payload))?
    else {
        return Err(EventKeyError::Foreign);
    };
    let task = TaskId::parse(event_task_id(&event).ok_or(EventKeyError::Foreign)?)?;
    Ok((TaskKey::from_event(subject, task)?, event))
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
    pub async fn refresh(&self, key: &TaskKey) -> Result<TaskProjection, ProjectionError> {
        let subject = key.event_subject();
        let row_key = key.row_key();
        for _ in 0..PROJECTION_CAS_ATTEMPTS {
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
            let events = read_subject_stream(&self.events, &subject, &subject, row.revision + 1, tail)
                .await
                .map_err(storage)?;
            for event in events {
                fold(&mut row, &event)?;
            }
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
            if written.is_ok() {
                return Ok(row);
            }
        }
        Err(ProjectionError::Contended)
    }

    /// Every present task of one owner. An unreadable row is skipped so it
    /// cannot hide the others.
    pub async fn list(&self, owner: &CommandPrincipal) -> Result<Vec<(TaskKey, TaskProjection)>, ProjectionError> {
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
            let state = row_state(&row);
            if !state.is_present() {
                continue;
            }
            match TaskId::parse(state.task_id.as_deref().unwrap_or_default()) {
                Ok(task) => rows.push((TaskKey::new(owner.clone(), task), row)),
                Err(error) => tracing::warn!(%error, row = %row_key, "skipping task row with an invalid id"),
            }
        }
        Ok(rows)
    }

    /// Reads the event recorded at `position`, for answering a retried command.
    pub(crate) async fn recorded(&self, key: &TaskKey, position: u64) -> Result<StreamEvent, ProjectionError> {
        let message = self.events.get_raw_message(position).await.map_err(storage)?;
        record_stream_message(message, key.event_subject()).map_err(storage)
    }

    /// Projects whatever was recorded while no process was running.
    pub async fn catch_up(&self) -> Result<(), CatchUpError<ProjectionError, ProjectionError>> {
        Projector::new(self.events.clone(), PROJECTOR_NAME, Checkpoint(self.rows.clone()))
            .catch_up(Apply(self))
            .await
            .map(drop)
    }
}

fn fold(row: &mut TaskProjection, event: &StreamEvent) -> Result<(), ProjectionError> {
    let (_, decoded) = decode_recorded(&event.stream_id, &event.event.r#type, &event.event.content).map_err(history)?;
    let state = row_state(row).evolve(&decoded).map_err(history)?;
    row.state = MessageField::some(state_v1alpha1::TaskState::from(state));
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
    Ok(())
}

impl SnapshotRead<state_v1alpha1::TaskState, TaskKey> for Tasks {
    type Error = ProjectionError;

    async fn read_snapshot(
        &self,
        request: ReadSnapshotRequest<'_, TaskKey>,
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
impl SnapshotWrite<state_v1alpha1::TaskState, TaskKey> for Tasks {
    type Error = ProjectionError;

    async fn write_snapshot(
        &self,
        _request: WriteSnapshotRequest<'_, state_v1alpha1::TaskState, TaskKey>,
    ) -> Result<WriteSnapshotResponse, Self::Error> {
        Ok(WriteSnapshotResponse)
    }
}

/// Kept in the row bucket, so deleting the bucket also restarts the rebuild.
struct Checkpoint(kv::Store);

impl ProjectionCheckpointStore for Checkpoint {
    type Error = ProjectionError;

    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        Ok(self
            .0
            .get(CHECKPOINT_KEY)
            .await
            .map_err(storage)?
            .and_then(|bytes| std::str::from_utf8(&bytes).ok()?.parse().ok())
            .map_or(CheckpointSequence::NONE, CheckpointSequence::new))
    }

    async fn save(&self, checkpoint: CheckpointSequence) -> Result<(), Self::Error> {
        self.0
            .put(CHECKPOINT_KEY, checkpoint.as_u64().to_string().into())
            .await
            .map(drop)
            .map_err(storage)
    }
}

struct Apply<'a>(&'a Tasks);

impl ProjectionApply for Apply<'_> {
    type Error = ProjectionError;

    async fn apply(&mut self, event: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(event.stream_position);
        let outcome = match decode_recorded(&event.stream_id, &event.event.r#type, &event.event.content) {
            Ok((key, _)) => self.0.refresh(&key).await.map(drop),
            Err(error) => Err(history(error)),
        };
        match outcome {
            // One task with an unreadable history must not stop the others.
            Err(error @ ProjectionError::History(_)) => {
                tracing::error!(%error, sequence = sequence.as_u64(), "skipping unreadable task event");
                Ok(sequence)
            }
            outcome => outcome.map(|()| sequence),
        }
    }
}
