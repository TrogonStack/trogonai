//! Restartable tenant-scoped owner feed into [`super::ProjectLifecyclePublisher`].
//!
//! Opens existing protected Project history and a durable KV checkpoint, then
//! drives [`super::ProjectLifecyclePublisher::apply`] for this tenant only.
//! Team hosts stay read-only: this feed never grants them write access.
//!
//! Checkpoints bind the events stream and `RESOURCE_HIERARCHY` incarnations and
//! advance only with compare-and-set so concurrent feeds stay monotonic.
//! Conflicts are retried; other failures fail closed without moving past the
//! bad record. Catch-up verifies both live streams before and after, including
//! no-op runs. Unknown event types on an exact Project subject fail closed.

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::projector::{
    CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply, ProjectionCheckpointStore,
};
use trogon_decider_nats::{SubjectScope, read_stream_range};
use trogon_decider_runtime::StreamEvent;
use trogon_nats::jetstream::JetStreamKeyValueUpdate;
use trogon_team_service::TeamServiceError;
use trogonai_proto::projects::projects::v1alpha1::{ProjectEvent, project_event::Event};
use trogonai_proto::teams::{ProjectId, TenantId};

use crate::{authority::Authority, constants::RESOURCE_HIERARCHY};

use super::{ProjectHistoryConfig, ProjectLifecyclePublisher, exact_id, require_history};

const PAGE_SIZE: u64 = 128;
const CHECKPOINT_VERSION: &str = "project-lifecycle-hierarchy/v1";
const CONFLICT_RETRIES: u32 = 3;

/// Durable catch-up position for one tenant's hierarchy lifecycle feed.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("hierarchy lifecycle checkpoint bucket: {0}")]
    Bucket(String),
    #[error("hierarchy lifecycle checkpoint conflict limit reached")]
    Contended,
    #[error("invalid Project history range or checkpoint beyond the stream tail")]
    Range,
    #[error("hierarchy lifecycle checkpoint value is not a bound sequence")]
    Malformed,
    #[error("hierarchy lifecycle checkpoint metadata does not match the live streams")]
    WrongMetadata,
    #[error("hierarchy lifecycle source streams were replaced or lost retention guarantees")]
    Replaced,
}

struct CheckpointRecord {
    events_created: String,
    hierarchy_created: String,
    sequence: u64,
}

impl CheckpointRecord {
    fn encode(&self) -> bytes::Bytes {
        format!(
            "{CHECKPOINT_VERSION}\n{}\n{}\n{}",
            self.events_created, self.hierarchy_created, self.sequence
        )
        .into()
    }

    fn decode(value: &[u8]) -> Result<Self, CheckpointError> {
        let text = std::str::from_utf8(value).map_err(|_| CheckpointError::Malformed)?;
        let mut lines = text.lines();
        let version = lines.next().ok_or(CheckpointError::Malformed)?;
        if version != CHECKPOINT_VERSION {
            return Err(CheckpointError::Malformed);
        }
        let events_created = lines.next().ok_or(CheckpointError::Malformed)?.to_owned();
        let hierarchy_created = lines.next().ok_or(CheckpointError::Malformed)?.to_owned();
        let sequence = lines
            .next()
            .ok_or(CheckpointError::Malformed)?
            .parse::<u64>()
            .map_err(|_| CheckpointError::Malformed)?;
        if sequence == 0 || lines.next().is_some() || events_created.is_empty() || hierarchy_created.is_empty() {
            return Err(CheckpointError::Malformed);
        }
        Ok(Self {
            events_created,
            hierarchy_created,
            sequence,
        })
    }
}

struct KvCheckpoint {
    bucket: Authority,
    key: String,
    events_created: String,
    hierarchy_created: String,
}

impl KvCheckpoint {
    fn new(
        bucket: Authority,
        key: impl Into<String>,
        events_created: impl Into<String>,
        hierarchy_created: impl Into<String>,
    ) -> Self {
        Self {
            bucket,
            key: key.into(),
            events_created: events_created.into(),
            hierarchy_created: hierarchy_created.into(),
        }
    }

    fn matches_live(&self, record: &CheckpointRecord) -> bool {
        record.events_created == self.events_created && record.hierarchy_created == self.hierarchy_created
    }

    fn record(&self, sequence: CheckpointSequence) -> CheckpointRecord {
        CheckpointRecord {
            events_created: self.events_created.clone(),
            hierarchy_created: self.hierarchy_created.clone(),
            sequence: sequence.as_u64(),
        }
    }
}

impl ProjectionCheckpointStore for KvCheckpoint {
    type Error = CheckpointError;

    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        let entry = self
            .bucket
            .read_revision(self.key.as_str())
            .await
            .map_err(|error| CheckpointError::Bucket(error.to_string()))?;
        let Some(entry) = entry else {
            return Ok(CheckpointSequence::NONE);
        };
        if entry.operation != kv::Operation::Put {
            return Err(CheckpointError::Malformed);
        }
        let record = CheckpointRecord::decode(&entry.value)?;
        if !self.matches_live(&record) {
            return Err(CheckpointError::WrongMetadata);
        }
        Ok(CheckpointSequence::new(record.sequence))
    }

    async fn save(&self, checkpoint: CheckpointSequence) -> Result<(), Self::Error> {
        let payload = self.record(checkpoint).encode();
        for _ in 0..=CONFLICT_RETRIES {
            let current = self
                .bucket
                .read_revision(&self.key)
                .await
                .map_err(|error| CheckpointError::Bucket(error.to_string()))?;
            let revision = match current {
                None => 0,
                Some(entry) if entry.operation == kv::Operation::Put => {
                    let current = CheckpointRecord::decode(&entry.value)?;
                    if !self.matches_live(&current) {
                        return Err(CheckpointError::WrongMetadata);
                    }
                    if current.sequence >= checkpoint.as_u64() {
                        return Ok(());
                    }
                    entry.revision
                }
                Some(_) => return Err(CheckpointError::Malformed),
            };
            match JetStreamKeyValueUpdate::update(self.bucket.bucket(), self.key.as_str(), payload.clone(), revision)
                .await
            {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => continue,
                Err(error) => return Err(CheckpointError::Bucket(error.to_string())),
            }
        }
        Err(CheckpointError::Contended)
    }
}

/// Failure while aligning hierarchy from one Project history record.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("invalid project lifecycle record or subject")]
    InvalidRecord,
    #[error(transparent)]
    Hierarchy(#[from] TeamServiceError),
}

/// Catch-up failure for [`ProjectLifecycleFeed`].
pub type CatchUpFailure = CatchUpError<CheckpointError, ApplyError>;

/// Restartable owner feed: protected Project history into `RESOURCE_HIERARCHY`.
///
/// Only the trusted hierarchy owner constructs and drives this feed. It never
/// creates the Project stream, checkpoint bucket, or hierarchy bucket.
pub struct ProjectLifecycleFeed {
    checkpoint: KvCheckpoint,
    apply: Apply,
    scope: SubjectScope,
}

impl ProjectLifecycleFeed {
    /// Opens existing Project history, hierarchy publisher, and checkpoint KV.
    ///
    /// The account's checkpoint bucket must already exist and be dedicated to
    /// this feed's keys. History must remain the protected, exact subject scope
    /// opened by [`ProjectLifecyclePublisher`].
    pub async fn open(
        js: &jetstream::Context,
        tenant: TenantId,
        history: ProjectHistoryConfig,
        checkpoints_bucket: &str,
    ) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) || checkpoints_bucket.trim().is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        if [RESOURCE_HIERARCHY, &history.snapshots_bucket].contains(&checkpoints_bucket) {
            return Err(TeamServiceError::InvalidInput);
        }
        let publisher = ProjectLifecyclePublisher::open(js, tenant.clone(), history.clone()).await?;
        let scope = SubjectScope::new(history.subject_prefix.as_str()).map_err(|_| TeamServiceError::InvalidInput)?;
        let checkpoints = Authority::open(js, checkpoints_bucket).await?;
        let events_created = publisher.history.events_stream().cached_info().created.to_string();
        let hierarchy_created = publisher
            .projection
            .store
            .bucket()
            .stream
            .cached_info()
            .created
            .to_string();
        let key = format!(
            "hierarchy.{}.{}.{}",
            hex(&history.events_stream),
            hex(&history.subject_prefix),
            hex(&tenant.value),
        );
        // Full-stream replay preserves the original subject for the tenant check.
        Ok(Self {
            checkpoint: KvCheckpoint::new(checkpoints, key, events_created, hierarchy_created),
            apply: Apply {
                publisher,
                tenant_prefix: format!("{}{}.", scope.as_prefix(), hex(&tenant.value)),
            },
            scope,
        })
    }

    /// Replays bounded pages through the tail observed at entry. A new append
    /// is handled on the next pass. Every record keeps its original subject.
    pub async fn catch_up(&mut self) -> Result<CatchUpOutcome, CatchUpFailure> {
        let mut checkpoint = self.checkpoint.load().await.map_err(CatchUpError::LoadCheckpoint)?;
        let tail = self.require_live().await.map_err(CatchUpError::LoadCheckpoint)?;
        if checkpoint.as_u64() > tail {
            return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
        }
        let mut events_applied = 0;
        while checkpoint.as_u64() < tail {
            let end = checkpoint.as_u64().saturating_add(PAGE_SIZE).min(tail);
            let events = read_stream_range(
                self.apply.publisher.history.events_stream(),
                checkpoint.next_from_sequence(),
                end,
            )
            .await
            .map_err(CatchUpError::Replay)?;
            if events.len() as u64 != end - checkpoint.as_u64() {
                return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
            }
            for record in events {
                let sequence = record.stream_position.as_u64();
                if sequence != checkpoint.next_from_sequence() {
                    return Err(CatchUpError::LoadCheckpoint(CheckpointError::Range));
                }
                checkpoint = (&self.apply)
                    .apply(record)
                    .await
                    .map_err(|source| CatchUpError::Apply { sequence, source })?;
                self.checkpoint
                    .save(checkpoint)
                    .await
                    .map_err(CatchUpError::SaveCheckpoint)?;
                events_applied += 1;
            }
        }
        self.require_live().await.map_err(CatchUpError::SaveCheckpoint)?;
        Ok(CatchUpOutcome {
            events_applied,
            checkpoint,
            reached_target: true,
        })
    }

    async fn require_live(&self) -> Result<u64, CheckpointError> {
        let publisher = &self.apply.publisher;
        let stream = publisher.history.events_stream();
        let events = stream.get_info().await.map_err(|_| CheckpointError::Replaced)?;
        if events.created != stream.cached_info().created {
            return Err(CheckpointError::Replaced);
        }
        require_history(&events.config, &self.scope).map_err(|_| CheckpointError::Replaced)?;
        if events.state.messages != events.state.last_sequence {
            return Err(CheckpointError::Range);
        }
        publisher
            .projection
            .store
            .stream_head()
            .await
            .map_err(|_| CheckpointError::Replaced)?;
        self.checkpoint
            .bucket
            .stream_head()
            .await
            .map_err(|_| CheckpointError::Replaced)?;
        Ok(events.state.last_sequence)
    }
}

struct Apply {
    publisher: ProjectLifecyclePublisher,
    tenant_prefix: String,
}

impl ProjectionApply for &Apply {
    type Error = ApplyError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(record.stream_position);
        let Some(project_token) = record.stream_id.strip_prefix(&self.tenant_prefix) else {
            // Foreign tenants must not wedge this owner's checkpoint.
            return Ok(sequence);
        };
        if project_token.is_empty() || project_token.contains('.') {
            return Err(ApplyError::InvalidRecord);
        }
        let project = ProjectId {
            value: decode_exact_id(project_token).ok_or(ApplyError::InvalidRecord)?,
        };
        if record.event.r#type != ProjectEvent::FULL_NAME {
            // Exact Project subjects must not skip unknown event types.
            return Err(ApplyError::InvalidRecord);
        }
        let body = ProjectEvent::decode_from_slice(&record.event.content).map_err(|_| ApplyError::InvalidRecord)?;
        let event = body.event.ok_or(ApplyError::InvalidRecord)?;
        if !super::event_project(&event).is_some_and(|id| id.value == project.value) {
            return Err(ApplyError::InvalidRecord);
        }
        if !matches!(
            event,
            Event::ProjectCreated(_) | Event::ProjectArchived(_) | Event::ProjectUnarchived(_)
        ) {
            return Ok(sequence);
        }
        apply_with_conflict_retry(&self.publisher, &project).await?;
        Ok(sequence)
    }
}

async fn apply_with_conflict_retry(
    publisher: &ProjectLifecyclePublisher,
    project: &ProjectId,
) -> Result<(), ApplyError> {
    let mut attempts = 0;
    loop {
        match publisher.apply(project).await {
            Ok(_) => return Ok(()),
            Err(TeamServiceError::Conflict) if attempts < CONFLICT_RETRIES => {
                attempts += 1;
            }
            Err(error) => return Err(ApplyError::Hierarchy(error)),
        }
    }
}

fn hex(value: &str) -> String {
    hex::encode(value.as_bytes())
}

fn decode_exact_id(token: &str) -> Option<String> {
    let bytes = hex::decode(token).ok()?;
    let value = String::from_utf8(bytes).ok()?;
    (exact_id(&value) && hex(&value) == token).then_some(value)
}

#[cfg(test)]
mod tests;
