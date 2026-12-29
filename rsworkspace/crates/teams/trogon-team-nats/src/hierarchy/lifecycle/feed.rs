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

use async_nats::jetstream;
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::SubjectScope;
use trogon_decider_nats::projector::{CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply};
use trogon_decider_runtime::StreamEvent;

use trogon_team_service::TeamServiceError;
use trogonai_proto::projects::projects::v1alpha1::{ProjectEvent, project_event::Event};
use trogonai_proto::teams::{ProjectId, TenantId};

use crate::{authority::Authority, constants::RESOURCE_HIERARCHY};

use super::{ProjectHistoryConfig, ProjectLifecyclePublisher, exact_id};

pub use super::super::checkpoint::CheckpointError;
use super::super::checkpoint::{CONFLICT_RETRIES, KvCheckpoint, decode_exact_id, hex};
const CHECKPOINT_VERSION: &str = "project-lifecycle-hierarchy/v1";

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
            checkpoint: KvCheckpoint::new(checkpoints, key, CHECKPOINT_VERSION, events_created, hierarchy_created),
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
        let publisher = &self.apply.publisher;
        self.checkpoint
            .catch_up(
                publisher.history.events_stream(),
                &publisher.projection.store,
                &self.scope,
                &self.apply,
            )
            .await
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

#[cfg(test)]
use super::super::checkpoint::PAGE_SIZE;
#[cfg(test)]
mod tests;
