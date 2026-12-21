//! Durable mutation claims for Connector administration.
//!
//! A request ID is claimed with an atomic create before an aggregate command
//! runs. The claim binds the authenticated owner, principal, method, parent,
//! target and exact intent. Retries replay a committed response, recover the
//! persisted command position, or report uncertainty without redispatching.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct AdminMutationKey {
    pub owner: String,
    pub principal: String,
    pub method: String,
    pub parent: String,
    pub request_id: String,
}

impl AdminMutationKey {
    pub fn storage_key(&self) -> String {
        format!(
            "mutation.v1.{}.{}.{}.{}.{}",
            hex::encode(&self.owner),
            hex::encode(&self.method),
            hex::encode(&self.parent),
            hex::encode(&self.principal),
            hex::encode(&self.request_id)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AdminMutationTargetKind {
    Release,
    ProviderApp,
    Connection,
    AuthorizationAttempt,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdminMutationTarget {
    pub kind: AdminMutationTargetKind,
    pub parent: String,
    pub resource_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AdminMutationPhase {
    Claimed,
    Committed,
    OutcomeUnknown,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdminMutationClaim {
    pub method: String,
    pub parent: String,
    pub target: AdminMutationTarget,
    pub intent_digest: [u8; 32],
    pub command_id: String,
    pub phase: AdminMutationPhase,
    pub response: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminMutationRecord {
    pub claim: AdminMutationClaim,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminMutationCreate {
    Created(u64),
    AlreadyExists,
}

pub trait AdminMutationStore {
    type Error: std::error::Error + Send + Sync + 'static;

    fn create(
        &self,
        key: &AdminMutationKey,
        claim: &AdminMutationClaim,
    ) -> impl Future<Output = Result<AdminMutationCreate, Self::Error>> + Send;

    fn load(
        &self,
        key: &AdminMutationKey,
    ) -> impl Future<Output = Result<Option<AdminMutationRecord>, Self::Error>> + Send;

    fn compare_and_swap(
        &self,
        key: &AdminMutationKey,
        expected_revision: u64,
        claim: &AdminMutationClaim,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

#[derive(Clone, Default)]
pub struct InMemoryAdminMutations {
    entries: Arc<Mutex<HashMap<AdminMutationKey, AdminMutationRecord>>>,
}

impl InMemoryAdminMutations {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AdminMutationStore for InMemoryAdminMutations {
    type Error = std::convert::Infallible;

    async fn create(
        &self,
        key: &AdminMutationKey,
        claim: &AdminMutationClaim,
    ) -> Result<AdminMutationCreate, Self::Error> {
        let mut entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if entries.contains_key(key) {
            return Ok(AdminMutationCreate::AlreadyExists);
        }
        entries.insert(
            key.clone(),
            AdminMutationRecord {
                claim: claim.clone(),
                revision: 1,
            },
        );
        Ok(AdminMutationCreate::Created(1))
    }

    async fn load(&self, key: &AdminMutationKey) -> Result<Option<AdminMutationRecord>, Self::Error> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned())
    }

    async fn compare_and_swap(
        &self,
        key: &AdminMutationKey,
        expected_revision: u64,
        claim: &AdminMutationClaim,
    ) -> Result<bool, Self::Error> {
        let mut entries = self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(current) = entries.get_mut(key) else {
            return Ok(false);
        };
        if current.revision != expected_revision {
            return Ok(false);
        }
        current.claim = claim.clone();
        current.revision = current.revision.saturating_add(1);
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
