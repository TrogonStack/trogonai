//! Owner-side JetStream projection for `RESOURCE_HIERARCHY`.
//!
//! The hierarchy owner publishes committed Project and Agent history through
//! [`super::ProjectLifecycleFeed`] and [`super::AgentPlacementFeed`]. The owner
//! opens existing resources. Team hosts read through [`super::LiveTeamHierarchy`].
//!
//! # Key contract
//!
//! Encode each key component in lowercase hex over the UTF-8 bytes of its ID.
//!
//! | Key | Current value | Mutation |
//! | --- | --- | --- |
//! | `projects.<tenant>.<project>` | `live` | Delete on Project closure |
//! | `agents.<tenant>.<agent>` | Raw Project ID bytes | Replace on move; delete on removal |
//!
//! Creates use revision-zero CAS so retained delete markers cannot resurrect
//! placement. Place and move also fence against the native stream head captured
//! before destination and placement reads, so a Project closure that advances
//! the stream cannot commit after the live check.

use std::num::NonZeroUsize;

use async_nats::jetstream::{self, kv};
use bytes::Bytes;
use trogon_nats::{
    NatsToken,
    jetstream::{
        JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate, NativeKvCasError, NativeKvExpectation,
        NativeKvKey, NativeKvScope, NativeKvUpdate, conditional_native_kv_update,
    },
};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use crate::{
    authority::Authority,
    constants::{RESOURCE_HIERARCHY, VALUE_LIMIT},
};

#[cfg(test)]
use super::ObservationGate;
use super::{agent_key, exact_id, project_key};

const LIVE: &[u8] = b"live";

/// Publishes live Project and Agent placement into `RESOURCE_HIERARCHY`.
///
/// Only the trusted hierarchy owner constructs and drives this publisher. It is
/// not an unguarded Team or client endpoint.
pub struct ResourceHierarchyProjection {
    tenant: TenantId,
    context: jetstream::Context,
    scope: NativeKvScope,
    pub(super) store: Authority,
    #[cfg(test)]
    after_observation: std::sync::Mutex<Option<std::sync::Arc<ObservationGate>>>,
}

impl ResourceHierarchyProjection {
    /// Opens the native `RESOURCE_HIERARCHY` bucket and refuses an unsafe KV profile.
    ///
    /// Never creates or recreates the bucket. Bound to one tenant: every write
    /// uses that tenant's key prefix and refuses foreign ownership.
    pub async fn open(js: &jetstream::Context, tenant: TenantId) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let name = NatsToken::new(RESOURCE_HIERARCHY).map_err(|_| TeamServiceError::InvalidInput)?;
        let scope = NativeKvScope::new(name).map_err(|_| TeamServiceError::Unavailable)?;
        Ok(Self {
            tenant,
            context: js.clone(),
            scope,
            store: Authority::open(js, RESOURCE_HIERARCHY).await?,
            #[cfg(test)]
            after_observation: std::sync::Mutex::new(None),
        })
    }

    /// Mark a Project live under this tenant.
    ///
    /// `expected_revision == 0` creates only when the key has no retained
    /// history. A positive revision reaffirms the exact live Put. A deleted key
    /// cannot be resurrected through revision zero.
    pub async fn publish_live_project(
        &self,
        project: &ProjectId,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        if !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = project_key(&self.tenant, project);
        match self.store.read(&key).await? {
            None if expected_revision == 0 => {}
            None => return Err(TeamServiceError::NotFound),
            Some(current) if current.revision != expected_revision => return Err(TeamServiceError::Conflict),
            Some(current) if current.value.as_ref() != LIVE => return Err(TeamServiceError::Denied),
            Some(current) => return Ok(current.revision),
        }
        JetStreamKeyValueUpdate::update(self.store.bucket(), &key, LIVE.into(), expected_revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
                _ => TeamServiceError::Unavailable,
            })
    }

    /// Close a live Project only when the observed revision still holds.
    pub async fn close_project(&self, project: &ProjectId, expected_revision: u64) -> Result<(), TeamServiceError> {
        if !exact_id(&project.value) || expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = project_key(&self.tenant, project);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision {
            return Err(TeamServiceError::Conflict);
        }
        if current.value.as_ref() != LIVE {
            return Err(TeamServiceError::Denied);
        }
        delete_at(self.store.bucket(), &key, expected_revision).await
    }

    /// Place an Agent in a live Project.
    ///
    /// Creates only when the key is absent. An identical live placement is
    /// confirmed. A different Project on the same Agent is refused; use
    /// [`Self::move_agent`]. Unknown or closed destination ownership is Denied.
    /// Destination and placement are observed only after the native stream head
    /// is captured, so a concurrent Project closure that advances the stream
    /// cannot commit the placement.
    pub async fn place_agent(&self, agent: &AgentId, project: &ProjectId) -> Result<u64, TeamServiceError> {
        if !exact_id(&agent.value) || !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        let payload = project.value.as_bytes();
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        let head = self.store.stream_head().await?;
        self.require_live_project(project).await?;
        let key = agent_key(&self.tenant, agent);
        if let Some(current) = self.store.read(&key).await? {
            if current.value.as_ref() == payload {
                return self.confirm_placement(head, current.revision).await;
            }
            return Err(TeamServiceError::Denied);
        }
        #[cfg(test)]
        self.pause_after_observation().await;
        self.commit_agent(&key, Bytes::copy_from_slice(payload), 0, head).await
    }

    /// Move an Agent to another live Project at the exact observed revision.
    ///
    /// Destination and placement are observed only after the native stream head
    /// is captured, so a concurrent Project closure that advances the stream
    /// cannot commit the move.
    pub async fn move_agent(
        &self,
        agent: &AgentId,
        to_project: &ProjectId,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        if !exact_id(&agent.value) || !exact_id(&to_project.value) || expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let payload = to_project.value.as_bytes();
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        let head = self.store.stream_head().await?;
        self.require_live_project(to_project).await?;
        let key = agent_key(&self.tenant, agent);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision {
            return Err(TeamServiceError::Conflict);
        }
        let from = std::str::from_utf8(&current.value).map_err(|_| TeamServiceError::Denied)?;
        if !exact_id(from) {
            return Err(TeamServiceError::Denied);
        }
        if from == to_project.value {
            return self.confirm_placement(head, current.revision).await;
        }
        #[cfg(test)]
        self.pause_after_observation().await;
        self.commit_agent(&key, Bytes::copy_from_slice(payload), expected_revision, head)
            .await
    }

    /// A committed re-placement can replace only the observed deletion.
    pub(super) async fn reinstate_agent(
        &self,
        agent: &AgentId,
        project: &ProjectId,
        revision: u64,
    ) -> Result<u64, TeamServiceError> {
        if !exact_id(&agent.value) || !exact_id(&project.value) || revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let head = self.store.stream_head().await?;
        self.require_live_project(project).await?;
        let key = agent_key(&self.tenant, agent);
        let current = self
            .store
            .read_revision(&key)
            .await?
            .ok_or(TeamServiceError::Conflict)?;
        if current.operation != kv::Operation::Delete || current.revision != revision {
            return Err(TeamServiceError::Conflict);
        }
        self.commit_agent(&key, Bytes::copy_from_slice(project.value.as_bytes()), revision, head)
            .await
    }

    /// Remove an Agent placement only when the observed revision still holds.
    pub async fn remove_agent(&self, agent: &AgentId, expected_revision: u64) -> Result<(), TeamServiceError> {
        if !exact_id(&agent.value) || expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = agent_key(&self.tenant, agent);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision {
            return Err(TeamServiceError::Conflict);
        }
        let project = std::str::from_utf8(&current.value).map_err(|_| TeamServiceError::Denied)?;
        if !exact_id(project) {
            return Err(TeamServiceError::Denied);
        }
        delete_at(self.store.bucket(), &key, expected_revision).await
    }

    async fn require_live_project(&self, project: &ProjectId) -> Result<(), TeamServiceError> {
        let key = project_key(&self.tenant, project);
        let Some(entry) = self.store.read(&key).await? else {
            return Err(TeamServiceError::Denied);
        };
        if entry.value.as_ref() != LIVE {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }

    // A matching placement needs the same stable destination as a write.
    async fn confirm_placement(&self, head: u64, revision: u64) -> Result<u64, TeamServiceError> {
        #[cfg(test)]
        self.pause_after_observation().await;
        if self.store.stream_head().await? != head {
            return Err(TeamServiceError::Conflict);
        }
        Ok(revision)
    }

    async fn commit_agent(
        &self,
        key: &str,
        value: Bytes,
        expected_key: u64,
        expected_global: u64,
    ) -> Result<u64, TeamServiceError> {
        let native_key = NativeKvKey::new(key).map_err(|_| TeamServiceError::InvalidInput)?;
        let expectation = NativeKvExpectation::from_sequences(expected_key, expected_global)
            .map_err(|_| TeamServiceError::Conflict)?;
        let limit = NonZeroUsize::new(VALUE_LIMIT).ok_or(TeamServiceError::InvalidInput)?;
        let request = NativeKvUpdate::new(&self.scope, &native_key, value, expectation, limit);
        match conditional_native_kv_update(&self.context, request).await {
            Ok(revision) => Ok(revision.get()),
            Err(NativeKvCasError::Conflict) => Err(TeamServiceError::Conflict),
            Err(
                NativeKvCasError::InvalidExpectation | NativeKvCasError::InvalidKey | NativeKvCasError::EnvelopeLimit,
            ) => Err(TeamServiceError::InvalidInput),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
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

pub(super) async fn delete_at(bucket: &kv::Store, key: &str, expected_revision: u64) -> Result<(), TeamServiceError> {
    match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(bucket, key, Some(expected_revision)).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
        Err(_) => Err(TeamServiceError::Unavailable),
    }
}

#[cfg(test)]
mod tests;
