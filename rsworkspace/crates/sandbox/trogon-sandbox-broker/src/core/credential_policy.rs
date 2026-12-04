//! Commits each lease's credential policy for the credential broker's fence.
//!
//! The policy is the set of credential references the lease's spec names. It
//! is committed before a lease is dispatched (revision 1), amended whenever a
//! network policy update changes the set (a higher revision), and deleted when
//! the lease is released. An amendment never recreates a deleted policy. The
//! credential broker resolves only references the committed policy names at
//! the revision a caller presents.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::SystemTime;

use tracing::warn;
use trogon_sandbox_contract::{
    CredentialError, CredentialIssueRequest, DarwinGuestRelays, LeaseError, LeaseId, LeaseRecord, LeaseRequest,
    SandboxSpec, TenantId,
};
use trogon_sandbox_credential_broker::{
    CommittedPolicyWriter, CredentialBroker, GitCredential, GitCredentialBinding, PolicyStoreError,
};
use trogon_sandbox_protocol::credential_references;

use super::BrokerCore;

fn policy_write_failed(error: PolicyStoreError) -> LeaseError {
    LeaseError::Backend {
        message: format!("committing the credential policy failed: {error}"),
    }
}

enum GitCredentialTtl {
    Exact,
    CapToLease,
}

impl BrokerCore {
    /// Resolves exact custody for a host-side relay before releasing credential material to it.
    pub async fn issue_git_credential(
        &self,
        credentials: &CredentialBroker,
        tenant: &TenantId,
        binding: &GitCredentialBinding,
        request: CredentialIssueRequest,
    ) -> Result<GitCredential, CredentialError> {
        self.issue_git_credential_with_ttl(credentials, tenant, binding, request, GitCredentialTtl::Exact)
            .await
    }

    pub(crate) async fn issue_git_relay_credential(
        &self,
        credentials: &CredentialBroker,
        tenant: &TenantId,
        binding: &GitCredentialBinding,
        request: CredentialIssueRequest,
    ) -> Result<GitCredential, CredentialError> {
        self.issue_git_credential_with_ttl(credentials, tenant, binding, request, GitCredentialTtl::CapToLease)
            .await
    }

    async fn issue_git_credential_with_ttl(
        &self,
        credentials: &CredentialBroker,
        tenant: &TenantId,
        binding: &GitCredentialBinding,
        mut request: CredentialIssueRequest,
        ttl: GitCredentialTtl,
    ) -> Result<GitCredential, CredentialError> {
        let lease_id = &binding.attempt.lease_id;
        let _attempt = self.attempt_lock(lease_id).lock_owned().await;
        let record = self
            .owned_lease(tenant, lease_id)
            .await
            .map_err(|_| GitCredentialBinding::denied())?;
        if let GitCredentialTtl::CapToLease = ttl {
            let remaining = record
                .deadline
                .duration_since(SystemTime::now())
                .map_err(|_| GitCredentialBinding::denied())?;
            // Leave one second for the credential broker's own deadline check.
            let seconds = u32::try_from(remaining.as_secs().saturating_sub(1)).unwrap_or(u32::MAX);
            request.ttl_seconds =
                NonZeroU32::new(request.ttl_seconds.get().min(seconds)).ok_or_else(GitCredentialBinding::denied)?;
        }
        let response = credentials.issue_git_credential(&record, binding, request).await?;
        let current = self
            .owned_lease(tenant, lease_id)
            .await
            .map_err(|_| GitCredentialBinding::denied())?;
        let now = SystemTime::now();
        if response.expires_at <= now || response.expires_at > current.deadline || !binding.permits_lease(&current, now)
        {
            return Err(GitCredentialBinding::denied());
        }
        Ok(response)
    }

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

    pub(super) async fn commit_targeted_credential_policy(
        &self,
        record: &LeaseRecord,
        request: &LeaseRequest,
    ) -> Result<(), LeaseError> {
        let Some(relays) = DarwinGuestRelays::requested_by(request).filter(|relays| relays.wants_git()) else {
            return self
                .commit_credential_policy(&record.tenant, &record.lease_id, &record.spec)
                .await;
        };
        #[cfg(unix)]
        {
            let writer = self
                .committed_policies
                .as_ref()
                .ok_or_else(|| LeaseError::InvalidSpec {
                    reason: "Git relay requires durable credential policy".into(),
                })?;
            let authorization = self.git_relay_authorization(record, relays).await?;
            let revision = writer
                .commit(
                    &record.tenant,
                    &record.lease_id,
                    super::git_relay::git_relay_references(&authorization),
                )
                .await
                .map_err(policy_write_failed)?;
            self.listen_git_relay(authorization, revision)
        }
        #[cfg(not(unix))]
        {
            let _ = relays;
            Err(LeaseError::InvalidSpec {
                reason: "Git relay is unavailable on this broker".into(),
            })
        }
    }

    /// Commits the references `spec` names for a running lease whose policy is
    /// already committed. A lease released since its policy was read has none,
    /// so the change is denied instead of committing a policy for it again.
    pub(crate) async fn amend_credential_policy(
        &self,
        record: &LeaseRecord,
        updated: &LeaseRecord,
    ) -> Result<(), LeaseError> {
        let Some(writer) = &self.committed_policies else {
            return Ok(());
        };
        let references = credential_references(&updated.spec);
        #[cfg(unix)]
        let references = match (
            super::git_relay::git_relay_routes(record),
            super::git_relay::git_relay_routes(updated),
        ) {
            (None, None) => references,
            (Some(old), Some(new)) if old == new => {
                super::git_relay::git_relay_references(&self.git_relay_authorization(updated, new).await?)
            }
            _ => {
                return Err(LeaseError::InvalidSpec {
                    reason: "Git relay routes are fixed by the lease".into(),
                });
            }
        };
        #[cfg(not(unix))]
        let _ = record;
        writer
            .amend(&updated.tenant, &updated.lease_id, references)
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
        #[cfg(unix)]
        if let Some(relay) = &self.git_relay {
            relay.stop_lease(lease_id);
        }
        match &self.committed_policies {
            Some(writer) => writer.revoke(tenant, lease_id).await,
            None => Ok(()),
        }
    }
}
