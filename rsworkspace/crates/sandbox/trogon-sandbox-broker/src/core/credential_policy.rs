//! Commits each lease's credential policy for the credential broker's fence.
//!
//! The policy is the set of credential references the lease's spec names. It
//! is committed before a lease is dispatched (revision 1), amended whenever a
//! network policy update changes the set (a higher revision), and deleted when
//! the lease is released. An amendment never recreates a deleted policy. The
//! credential broker resolves only references the committed policy names at
//! the revision a caller presents.

use std::sync::Arc;

use tracing::warn;
use trogon_sandbox_contract::{LeaseError, LeaseId, SandboxSpec, TenantId};
use trogon_sandbox_credential_broker::{CommittedPolicyWriter, PolicyStoreError};
use trogon_sandbox_protocol::credential_references;

use super::BrokerCore;

fn policy_write_failed(error: PolicyStoreError) -> LeaseError {
    LeaseError::Backend {
        message: format!("committing the credential policy failed: {error}"),
    }
}

impl BrokerCore {
    /// Commits credential policies through `writer`. Without it nothing is
    /// committed, which is how the broker ran before the fence existed.
    pub fn with_committed_policy_writer(mut self, writer: Arc<dyn CommittedPolicyWriter>) -> Self {
        self.committed_policies = Some(writer);
        self
    }

    /// [`Self::with_committed_policy_writer`] for a writer that may be absent.
    pub fn with_committed_policy_writer_if(mut self, writer: Option<Arc<dyn CommittedPolicyWriter>>) -> Self {
        if writer.is_some() {
            self.committed_policies = writer;
        }
        self
    }

    /// Commits the references `spec` names for the lease. A store failure
    /// denies the request rather than leaving a lease with no policy behind.
    /// Without a writer nothing is committed.
    pub(crate) async fn commit_credential_policy(
        &self,
        tenant: &TenantId,
        lease_id: &LeaseId,
        spec: &SandboxSpec,
    ) -> Result<(), LeaseError> {
        let Some(writer) = &self.committed_policies else {
            return Ok(());
        };
        writer
            .commit(tenant, lease_id, credential_references(spec))
            .await
            .map(|_| ())
            .map_err(policy_write_failed)
    }

    /// Commits the references `spec` names for a running lease whose policy is
    /// already committed. A lease released since its policy was read has none,
    /// so the change is denied instead of committing a policy for it again.
    pub(crate) async fn amend_credential_policy(
        &self,
        tenant: &TenantId,
        lease_id: &LeaseId,
        spec: &SandboxSpec,
    ) -> Result<(), LeaseError> {
        let Some(writer) = &self.committed_policies else {
            return Ok(());
        };
        writer
            .amend(tenant, lease_id, credential_references(spec))
            .await
            .map(|_| ())
            .map_err(policy_write_failed)
    }

    /// Deletes the lease's committed policy. Best effort, for a lease that
    /// never ran: a failure here is logged.
    pub(crate) async fn revoke_credential_policy(&self, tenant: &TenantId, lease_id: &LeaseId) {
        if let Err(error) = self.try_revoke_credential_policy(tenant, lease_id).await {
            warn!(%error, lease_id = %lease_id, "failed to delete the committed credential policy");
        }
    }

    /// Deletes the lease's committed policy. A release returns the failure so
    /// its marker stays and the reconciler deletes the policy later.
    pub(crate) async fn try_revoke_credential_policy(
        &self,
        tenant: &TenantId,
        lease_id: &LeaseId,
    ) -> Result<(), PolicyStoreError> {
        match &self.committed_policies {
            Some(writer) => writer.revoke(tenant, lease_id).await,
            None => Ok(()),
        }
    }
}
