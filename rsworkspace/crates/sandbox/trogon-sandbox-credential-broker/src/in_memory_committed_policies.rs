use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use trogon_sandbox_contract::{LeaseId, PullSecretId, TenantId};

use crate::when_missing::WhenMissing;
use crate::{CommittedPolicy, CommittedPolicyStore, CommittedPolicyWriter, PolicyStoreError, StaleCommitError};

type PolicyKey = (TenantId, LeaseId);

/// A committed-policy record held in memory.
#[derive(Default)]
pub struct InMemoryCommittedPolicies {
    policies: Mutex<HashMap<PolicyKey, CommittedPolicy>>,
}

impl InMemoryCommittedPolicies {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PolicyKey, CommittedPolicy>> {
        self.policies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Commits exactly `revision` for the lease. A revision that is not newer than the committed one is refused,
    /// so a replayed commit cannot roll the policy back.
    pub fn commit_revision(
        &self,
        tenant: TenantId,
        lease: LeaseId,
        revision: u64,
        references: impl IntoIterator<Item = PullSecretId>,
    ) -> Result<(), StaleCommitError> {
        let mut policies = self.lock();
        let key = (tenant, lease);
        if let Some(current) = policies.get(&key)
            && revision <= current.revision
        {
            return Err(StaleCommitError {
                current: current.revision,
                offered: revision,
            });
        }
        policies.insert(
            key,
            CommittedPolicy {
                revision,
                references: references.into_iter().collect(),
            },
        );
        Ok(())
    }

    /// Commits `references` for the lease; `missing` decides what happens when it has no record.
    fn write(
        &self,
        tenant: &TenantId,
        lease: &LeaseId,
        references: HashSet<PullSecretId>,
        missing: WhenMissing,
    ) -> Result<u64, PolicyStoreError> {
        let key = (tenant.clone(), lease.clone());
        let mut policies = self.lock();
        let revision = match policies.get(&key) {
            Some(current) if current.references == references => return Ok(current.revision),
            Some(current) => current.revision + 1,
            None if missing == WhenMissing::Create => 1,
            None => return Err(PolicyStoreError::NotCommitted),
        };
        policies.insert(key, CommittedPolicy { revision, references });
        Ok(revision)
    }

    /// Forgets the lease, so nothing resolves for it any more.
    pub fn forget(&self, tenant: &TenantId, lease: &LeaseId) {
        self.lock().remove(&(tenant.clone(), lease.clone()));
    }
}

#[async_trait]
impl CommittedPolicyStore for InMemoryCommittedPolicies {
    async fn committed(&self, tenant: &TenantId, lease: &LeaseId) -> Result<Option<CommittedPolicy>, PolicyStoreError> {
        Ok(self.lock().get(&(tenant.clone(), lease.clone())).cloned())
    }
}

#[async_trait]
impl CommittedPolicyWriter for InMemoryCommittedPolicies {
    async fn commit(
        &self,
        tenant: &TenantId,
        lease: &LeaseId,
        references: HashSet<PullSecretId>,
    ) -> Result<u64, PolicyStoreError> {
        self.write(tenant, lease, references, WhenMissing::Create)
    }

    async fn amend(
        &self,
        tenant: &TenantId,
        lease: &LeaseId,
        references: HashSet<PullSecretId>,
    ) -> Result<u64, PolicyStoreError> {
        self.write(tenant, lease, references, WhenMissing::Refuse)
    }

    async fn revoke(&self, tenant: &TenantId, lease: &LeaseId) -> Result<(), PolicyStoreError> {
        self.forget(tenant, lease);
        Ok(())
    }
}
