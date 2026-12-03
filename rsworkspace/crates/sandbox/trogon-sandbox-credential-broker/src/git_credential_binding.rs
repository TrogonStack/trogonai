use std::time::SystemTime;

use trogon_sandbox_contract::{
    CredentialError, CredentialIssueRequest, CredentialScope, GitCredentialOperation, GitRepositoryUrl,
    LeaseAttemptIdentity, LeaseRecord, LeaseStatus, PullSecretId, TenantId,
};

/// Git authority installed by the host for one exact running worker attempt.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GitCredentialBinding {
    pub tenant: TenantId,
    pub attempt: LeaseAttemptIdentity,
    pub reference: PullSecretId,
    pub repository: GitRepositoryUrl,
    pub operation: GitCredentialOperation,
}

impl GitCredentialBinding {
    pub fn permits_lease(&self, record: &LeaseRecord, now: SystemTime) -> bool {
        let target = &self.attempt.target;
        self.attempt.lease_id == record.lease_id
            && self.tenant == record.tenant
            && self.attempt.provider == record.provider
            && record.status == LeaseStatus::Running
            && record.deadline > now
            && record.freeze_in_flight.is_none()
            && record.worker_id.as_ref() == Some(&target.worker_id)
            && target.epoch.is_some()
            && record.epoch == target.epoch
            && record.dispatch_attempt.as_ref().is_some_and(|attempt| {
                attempt.id == target.attempt_id
                    && attempt.epoch == target.epoch
                    && attempt.cleanup_started_at.is_none()
                    && attempt.cleanup_reason.is_none()
                    && !attempt.sandbox_lost
            })
    }

    pub(crate) fn authorize(
        &self,
        record: &LeaseRecord,
        request: &CredentialIssueRequest,
        now: SystemTime,
    ) -> Result<(), CredentialError> {
        let requested_scope = CredentialScope::GitRepository {
            repository: self.repository.clone(),
            operation: self.operation,
        };
        if self.permits_lease(record, now)
            && request.pull_secret_id == self.reference
            && request.scope == requested_scope
            && request
                .fence
                .as_ref()
                .is_some_and(|fence| fence.lease_id == record.lease_id)
            && record
                .deadline
                .duration_since(now)
                .is_ok_and(|remaining| u64::from(request.ttl_seconds.get()) <= remaining.as_secs())
        {
            return Ok(());
        }
        Err(Self::denied())
    }

    pub fn denied() -> CredentialError {
        CredentialError::ScopeDenied {
            message: "Git credential requires an exact authorized running lease and repository operation".to_string(),
        }
    }
}
