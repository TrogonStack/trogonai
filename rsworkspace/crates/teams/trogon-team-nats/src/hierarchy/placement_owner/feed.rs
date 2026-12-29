//! Restartable tenant-scoped owner feed into [`super::AgentPlacementProjection`].
//!
//! Opens existing protected Agent placement history and a durable KV checkpoint,
//! then drives [`super::AgentPlacementProjection::apply`] for this tenant only.
//! Team hosts stay read-only: this feed never grants them write access.
//!
//! Checkpoints use a dedicated version and key scope, distinct from the Project
//! lifecycle feed, and advance only with compare-and-set so concurrent feeds
//! stay monotonic. Conflicts are retried; other failures fail closed without
//! moving past the bad record. Catch-up verifies both live streams before and
//! after, including no-op runs. Unknown event types on an exact Agent subject
//! fail closed. Virgin or missing placement history never authorizes removal of
//! a pre-existing hierarchy Agent: only committed place/move/remove facts drive
//! projection, and standing without a history head skips hierarchy mutation.

use async_nats::jetstream;
use buffa::{Message as _, MessageName as _};
use trogon_decider_nats::SubjectScope;
use trogon_decider_nats::projector::{CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply};
use trogon_decider_runtime::StreamEvent;
use trogon_team_service::TeamServiceError;
use trogonai_proto::hierarchy_agent_placements::{
    agents_v1alpha1,
    v1alpha1::{AgentPlacementEvent, agent_placement_event::Event},
};
use trogonai_proto::teams::{AgentId, TenantId};

use crate::{authority::Authority, constants::RESOURCE_HIERARCHY};

use super::super::checkpoint::{CONFLICT_RETRIES, KvCheckpoint, decode_exact_id, hex};
use super::super::exact_id;
use super::{AgentPlacementProjection, PlacementHistoryConfig};

const CHECKPOINT_VERSION: &str = "agent-placement-hierarchy/v1";

use super::super::checkpoint::CheckpointError;

/// Failure while aligning hierarchy from one Agent placement history record.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("invalid agent placement record or subject")]
    InvalidRecord,
    #[error(transparent)]
    Hierarchy(#[from] TeamServiceError),
}

/// Catch-up failure for [`AgentPlacementFeed`].
pub type CatchUpFailure = CatchUpError<CheckpointError, ApplyError>;

/// Restartable owner feed: protected Agent placement history into `RESOURCE_HIERARCHY`.
///
/// Only the trusted hierarchy owner constructs and drives this feed. It never
/// creates the placement stream, checkpoint bucket, or hierarchy bucket.
pub struct AgentPlacementFeed {
    checkpoint: KvCheckpoint,
    apply: Apply,
    scope: SubjectScope,
}

impl AgentPlacementFeed {
    /// Opens existing placement history, hierarchy publisher, and checkpoint KV.
    ///
    /// The account's checkpoint bucket must already exist and be dedicated to
    /// this feed's keys. History must remain the protected, exact subject scope
    /// opened by [`AgentPlacementProjection`].
    pub async fn open(
        js: &jetstream::Context,
        tenant: TenantId,
        history: PlacementHistoryConfig,
        checkpoints_bucket: &str,
    ) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) || checkpoints_bucket.trim().is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        if [RESOURCE_HIERARCHY, &history.snapshots_bucket].contains(&checkpoints_bucket) {
            return Err(TeamServiceError::InvalidInput);
        }
        let publisher = AgentPlacementProjection::open(js, tenant.clone(), history.clone()).await?;
        let scope = SubjectScope::new(history.subject_prefix.as_str()).map_err(|_| TeamServiceError::InvalidInput)?;
        let checkpoints = Authority::open(js, checkpoints_bucket).await?;
        let events_created = publisher.events().cached_info().created.to_string();
        let hierarchy_created = publisher.hierarchy().bucket().stream.cached_info().created.to_string();
        let key = format!(
            "hierarchy.placement.{}.{}.{}",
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
            .catch_up(publisher.events(), publisher.hierarchy(), &self.scope, &self.apply)
            .await
    }
}

struct Apply {
    publisher: AgentPlacementProjection,
    tenant_prefix: String,
}

impl ProjectionApply for &Apply {
    type Error = ApplyError;

    async fn apply(&mut self, record: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(record.stream_position);
        let Some(agent_token) = record.stream_id.strip_prefix(&self.tenant_prefix) else {
            // Foreign tenants must not wedge this owner's checkpoint.
            return Ok(sequence);
        };
        if agent_token.is_empty() || agent_token.contains('.') {
            return Err(ApplyError::InvalidRecord);
        }
        let agent = AgentId {
            value: decode_exact_id(agent_token).ok_or(ApplyError::InvalidRecord)?,
        };
        if record.event.r#type != AgentPlacementEvent::FULL_NAME {
            // Exact Agent subjects must not skip unknown event types.
            return Err(ApplyError::InvalidRecord);
        }
        let body =
            AgentPlacementEvent::decode_from_slice(&record.event.content).map_err(|_| ApplyError::InvalidRecord)?;
        let event = body.event.ok_or(ApplyError::InvalidRecord)?;
        if !event_agent(&event).is_some_and(|id| id.value == agent.value) {
            return Err(ApplyError::InvalidRecord);
        }
        // Latest committed standing is projected. Virgin history (no head) must
        // never authorize removing a pre-existing hierarchy Agent.
        apply_with_conflict_retry(&self.publisher, &agent).await?;
        Ok(sequence)
    }
}

async fn apply_with_conflict_retry(publisher: &AgentPlacementProjection, agent: &AgentId) -> Result<(), ApplyError> {
    let mut attempts = 0;
    loop {
        match publisher.apply(agent).await {
            Ok(_) => return Ok(()),
            Err(TeamServiceError::Conflict) if attempts < CONFLICT_RETRIES => {
                attempts += 1;
            }
            Err(error) => return Err(ApplyError::Hierarchy(error)),
        }
    }
}

fn event_agent(event: &Event) -> Option<&agents_v1alpha1::AgentId> {
    match event {
        Event::AgentPlaced(event) => event.agent_id.as_option(),
        Event::AgentMoved(event) => event.agent_id.as_option(),
        Event::AgentRemoved(event) => event.agent_id.as_option(),
    }
}

#[cfg(test)]
use super::super::checkpoint::PAGE_SIZE;
#[cfg(test)]
mod tests;
