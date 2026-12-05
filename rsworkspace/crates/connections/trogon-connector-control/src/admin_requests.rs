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
mod tests {
    use super::*;

    fn key() -> AdminMutationKey {
        AdminMutationKey {
            owner: "tenant:tenant".to_owned(),
            principal: "operator".to_owned(),
            method: "PublishRelease".to_owned(),
            parent: "linear".to_owned(),
            request_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        }
    }

    fn claim(phase: AdminMutationPhase) -> AdminMutationClaim {
        AdminMutationClaim {
            method: "PublishRelease".to_owned(),
            parent: "linear".to_owned(),
            target: AdminMutationTarget {
                kind: AdminMutationTargetKind::Release,
                parent: "linear".to_owned(),
                resource_id: "v1".to_owned(),
            },
            intent_digest: [7; 32],
            command_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            phase,
            response: None,
        }
    }

    #[tokio::test]
    async fn create_is_atomic_and_compare_and_swap_fences_completion() {
        let store = InMemoryAdminMutations::new();
        let key = key();
        let claimed = claim(AdminMutationPhase::Claimed);

        assert_eq!(
            store.create(&key, &claimed).await.expect("create"),
            AdminMutationCreate::Created(1)
        );
        assert_eq!(
            store.create(&key, &claimed).await.expect("duplicate"),
            AdminMutationCreate::AlreadyExists
        );

        let mut committed = claimed;
        committed.phase = AdminMutationPhase::Committed;
        committed.response = Some(vec![1, 2, 3]);
        assert!(!store.compare_and_swap(&key, 2, &committed).await.expect("stale CAS"));
        assert!(store.compare_and_swap(&key, 1, &committed).await.expect("current CAS"));

        let loaded = store.load(&key).await.expect("load").expect("record");
        assert_eq!(loaded.claim, committed);
        assert_eq!(loaded.revision, 2);
    }
}
