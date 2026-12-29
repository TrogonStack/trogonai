//! Authoritative Agent placement reconciliation into `RESOURCE_HIERARCHY`.
//!
//! # Ownership (ADR 0025, ADR 0066)
//!
//! Durable place/move/remove facts live in protected Agent placement history.
//! [`super::AgentPlacementOwner`] appends those facts. This publisher re-reads
//! one Agent's committed history and aligns `RESOURCE_HIERARCHY` through
//! [`crate::ResourceHierarchyProjection`] so Team hosts never receive write
//! access. Genesis placement and Team membership are never authority here.
//!
//! # Feed contract
//!
//! | Placement standing | RESOURCE_HIERARCHY mutation |
//! | --- | --- |
//! | Placed, no key history | `place_agent` (revision-zero create) |
//! | Placed, matching Put | Confirm exact revision |
//! | Placed, different Put | `move_agent` at that exact revision |
//! | Placed, retained Delete | Authenticated Put at that exact revision |
//! | Unplaced, live Put | `remove_agent` at that exact revision |
//! | Removed, Delete or absent | Confirm or record a tombstone |
//! | No history, existing projection | Refuse to alter placement |
//!
//! Revision-zero create cannot resurrect a retained delete marker, so reinstate
//! after removal CAS against the observed Delete revision here, the same reason
//! Project unarchive cannot call
//! [`crate::ResourceHierarchyProjection::publish_live_project`] with zero.
//!
//! # Concurrency fence
//!
//! [`AgentPlacementProjection::apply`] observes the hierarchy target revision
//! before replaying placement history. It refuses a target or history head that
//! changes before the mutation, and rechecks both after writes and no-op
//! confirms. A delayed place cannot overwrite a newer removal tombstone, and a
//! delayed removal confirm cannot succeed after a newer place. Missing or stale
//! live Project authority fails closed. Durable catch-up cursors stay with the
//! hierarchy owner that drives this publisher.

use async_nats::jetstream::{self, kv};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

#[cfg(test)]
use super::super::ObservationGate;
use super::super::{ResourceHierarchyProjection, agent_key, exact_id};
use super::{AgentPlacementOwner, PlacementHistoryConfig, PlacementView};
use crate::constants::VALUE_LIMIT;

/// Trusted feed from committed Agent placement history into `RESOURCE_HIERARCHY`.
///
/// Only the hierarchy owner constructs and drives this publisher. It never
/// creates the placement stream or the hierarchy bucket, and Team hosts do not
/// receive write access through it.
pub struct AgentPlacementProjection {
    tenant: TenantId,
    owner: AgentPlacementOwner,
    projection: ResourceHierarchyProjection,
    #[cfg(test)]
    after_observation: std::sync::Mutex<Option<std::sync::Arc<ObservationGate>>>,
}

impl AgentPlacementProjection {
    /// Opens existing placement history and the tenant-scoped hierarchy projection.
    pub async fn open(
        js: &jetstream::Context,
        tenant: TenantId,
        history: PlacementHistoryConfig,
    ) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant: tenant.clone(),
            owner: AgentPlacementOwner::open(js, tenant.clone(), history).await?,
            projection: ResourceHierarchyProjection::open(js, tenant).await?,
            #[cfg(test)]
            after_observation: std::sync::Mutex::new(None),
        })
    }

    pub(super) fn events(&self) -> &jetstream::stream::Stream {
        self.owner.history.events_stream()
    }

    pub(super) fn hierarchy(&self) -> &crate::authority::Authority {
        &self.projection.store
    }

    /// Replay only this tenant's placement history for one exact Agent.
    pub async fn standing(&self, agent: &AgentId) -> Result<PlacementView, TeamServiceError> {
        let view = self.owner.get(agent).await?;
        self.require_scope(&view, agent)?;
        Ok(view)
    }

    /// Align `RESOURCE_HIERARCHY` with committed placement history for one Agent.
    ///
    /// Observes the hierarchy target revision before replaying history, refuses
    /// a target or history head that moves before the mutation, and rechecks
    /// both after writes and no-op confirms. Returns the live Put revision when
    /// the Agent is placed, the Delete marker revision when removed from an
    /// existing key, or `0` when the Agent was never projected.
    pub async fn apply(&self, agent: &AgentId) -> Result<u64, TeamServiceError> {
        if !exact_id(&agent.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = agent_key(&self.tenant, agent);
        // Target first: a delayed place must not decide from a later Delete.
        let observed = self.projection.store.read_revision(&key).await?;
        let observed_mark = PlacementMark::from_entry(observed.as_ref())?;
        let standing = self.standing(agent).await?;
        #[cfg(test)]
        self.pause_after_observation().await;
        let current = self.projection.store.read_revision(&key).await?;
        if PlacementMark::from_entry(current.as_ref())? != observed_mark {
            return Err(TeamServiceError::Conflict);
        }
        self.require_history_head(agent, &standing).await?;
        // Missing history is not a removal. A restore can leave the live
        // projection intact while authoritative history is unavailable.
        if standing.revision.is_none() && current.is_some() {
            return Err(TeamServiceError::Unavailable);
        }
        let revision = match &standing.project {
            Some(project) => self.apply_placed(agent, project, current).await?,
            None if standing.revision.is_none() => 0,
            None => self.apply_unplaced(agent, current).await?,
        };
        self.require_history_head(agent, &standing).await?;
        self.require_applied_mark(agent, &standing, revision).await?;
        Ok(revision)
    }

    async fn apply_placed(
        &self,
        agent: &AgentId,
        project: &ProjectId,
        current: Option<kv::Entry>,
    ) -> Result<u64, TeamServiceError> {
        if !exact_id(&project.value) || project.value.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        match current {
            None => self.projection.place_agent(agent, project).await,
            Some(entry) if entry.operation == kv::Operation::Put => {
                let from = std::str::from_utf8(&entry.value).map_err(|_| TeamServiceError::Denied)?;
                if !exact_id(from) {
                    return Err(TeamServiceError::Denied);
                }
                if from == project.value {
                    self.projection.place_agent(agent, project).await
                } else {
                    self.projection.move_agent(agent, project, entry.revision).await
                }
            }
            Some(entry) if entry.operation == kv::Operation::Delete => {
                self.projection.reinstate_agent(agent, project, entry.revision).await
            }
            Some(_) => Err(TeamServiceError::Denied),
        }
    }

    async fn apply_unplaced(&self, agent: &AgentId, current: Option<kv::Entry>) -> Result<u64, TeamServiceError> {
        let key = agent_key(&self.tenant, agent);
        match current {
            None => super::super::projection::delete_at(self.projection.store.bucket(), &key, 0).await?,
            Some(entry) if entry.operation == kv::Operation::Put => {
                self.projection.remove_agent(agent, entry.revision).await?;
            }
            Some(entry) if entry.operation == kv::Operation::Delete => return Ok(entry.revision),
            Some(_) => return Err(TeamServiceError::Denied),
        }
        let closed = self
            .projection
            .store
            .read_revision(&key)
            .await?
            .ok_or(TeamServiceError::Unavailable)?;
        if closed.operation != kv::Operation::Delete {
            return Err(TeamServiceError::Conflict);
        }
        Ok(closed.revision)
    }

    async fn require_applied_mark(
        &self,
        agent: &AgentId,
        standing: &PlacementView,
        revision: u64,
    ) -> Result<(), TeamServiceError> {
        let after = self
            .projection
            .store
            .read_revision(&agent_key(&self.tenant, agent))
            .await?;
        match (&standing.project, after) {
            (Some(project), Some(entry))
                if entry.operation == kv::Operation::Put
                    && entry.value.as_ref() == project.value.as_bytes()
                    && entry.revision == revision =>
            {
                Ok(())
            }
            (None, None) if revision == 0 => Ok(()),
            (None, Some(entry)) if entry.operation == kv::Operation::Delete && entry.revision == revision => Ok(()),
            _ => Err(TeamServiceError::Conflict),
        }
    }

    async fn require_history_head(&self, agent: &AgentId, expected: &PlacementView) -> Result<(), TeamServiceError> {
        let current = self.standing(agent).await?;
        if current.project != expected.project || current.revision != expected.revision {
            return Err(TeamServiceError::Conflict);
        }
        Ok(())
    }

    fn require_scope(&self, view: &PlacementView, agent: &AgentId) -> Result<(), TeamServiceError> {
        if view.tenant != self.tenant || &view.agent != agent {
            return Err(TeamServiceError::Denied);
        }
        if let Some(project) = &view.project
            && !exact_id(&project.value)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }

    #[cfg(test)]
    async fn pause_after_observation(&self) {
        let gate = self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(gate) = gate {
            gate.pause().await;
        }
    }

    #[cfg(test)]
    fn arm_after_observation(&self) -> std::sync::Arc<ObservationGate> {
        let gate = std::sync::Arc::new(ObservationGate::default());
        *self
            .after_observation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::sync::Arc::clone(&gate));
        gate
    }
}

#[derive(Clone, Debug, PartialEq)]
enum PlacementMark {
    Absent,
    Placed { revision: u64, project: ProjectId },
    Deleted { revision: u64 },
    Other,
}

impl PlacementMark {
    fn from_entry(entry: Option<&kv::Entry>) -> Result<Self, TeamServiceError> {
        match entry {
            None => Ok(Self::Absent),
            Some(entry) if entry.operation == kv::Operation::Put => {
                let project = std::str::from_utf8(&entry.value).map_err(|_| TeamServiceError::Denied)?;
                if !exact_id(project) {
                    return Ok(Self::Other);
                }
                Ok(Self::Placed {
                    revision: entry.revision,
                    project: ProjectId {
                        value: project.to_owned(),
                    },
                })
            }
            Some(entry) if entry.operation == kv::Operation::Delete => Ok(Self::Deleted {
                revision: entry.revision,
            }),
            Some(_) => Ok(Self::Other),
        }
    }
}

#[cfg(test)]
mod tests;
