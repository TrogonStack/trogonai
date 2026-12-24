use std::num::NonZeroU32;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{
    CredentialId, CredentialScope, DispatchAttemptId, GitCredentialOperation, GitRepositoryUrl, LeaseEpoch, LeaseId,
    ProviderKind, ServiceAccountId, TenantId, TokenId, WorkerId,
};

/// A record of a credential being issued, revoked, or rotated, tagged by `event`.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CredentialAuditEvent {
    Issued {
        tenant: TenantId,
        credential_id: CredentialId,
        token_id: TokenId,
        scope: CredentialScope,
        ttl_seconds: NonZeroU32,
        requester: ServiceAccountId,
        at: SystemTime,
    },
    GitIssued {
        tenant: TenantId,
        credential_id: CredentialId,
        lease_id: LeaseId,
        provider: ProviderKind,
        worker_id: WorkerId,
        attempt_id: DispatchAttemptId,
        epoch: Option<LeaseEpoch>,
        repository: GitRepositoryUrl,
        operation: GitCredentialOperation,
        requester: ServiceAccountId,
        expires_at: SystemTime,
        at: SystemTime,
    },
    /// A Workload Authorization Grant was signed for `subject`, the agent's WIMSE identifier.
    GrantIssued {
        tenant: TenantId,
        subject: String,
        resource: String,
        audience: String,
        expires_at: SystemTime,
        at: SystemTime,
    },
    Revoked {
        token_id: TokenId,
        reason: String,
        at: SystemTime,
    },
    Rotated {
        credential_id: CredentialId,
        new_version: u32,
        at: SystemTime,
    },
}
