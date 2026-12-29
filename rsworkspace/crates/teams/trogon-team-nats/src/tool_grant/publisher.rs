//! Trusted publisher for Session `tool_decision` grants.
//!
//! Only the host-owned policy writer constructs and drives this publisher. It
//! never creates the `TEAM_TOOL_GRANTS` bucket and never authorizes a person by
//! itself: Project Admin membership and a live managed Session remain separate
//! checks on every use.

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team::tool_permission::{ToolPermissionScope, ToolPermissionStreamId};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::TenantId;

use super::{ToolGrantRecord, exact_id, exact_opaque, grant_key, unix_now_ms};
use crate::constants::TEAM_TOOL_GRANTS;
use crate::{authority::Authority, constants::VALUE_LIMIT};

/// Effective `tool_decision` grant facts only the trusted publisher may supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSessionToolGrant {
    pub scope: ToolPermissionScope,
    pub person_id: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at: u64,
}

impl TrustedSessionToolGrant {
    /// Refuse empty, wildcard, invalid scope, or non-future exclusive deadlines.
    pub fn validate(&self) -> Result<(), TeamServiceError> {
        let _ = ToolPermissionStreamId::try_from(self.scope.clone()).map_err(|_| TeamServiceError::InvalidInput)?;
        if !exact_opaque(&self.person_id) || self.expires_at == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        if self.expires_at <= unix_now_ms()? {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

/// Exact issuance receipt required for CAS revoke and read-only rechecks.
/// Store only in the trusted publisher's database. A restored receipt
/// is compared to current authority before any mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionToolGrantReceipt {
    pub(crate) revision: u64,
    pub(crate) bucket_created: String,
    pub(crate) expected: ToolGrantRecord,
}

impl SessionToolGrantReceipt {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn expires_at(&self) -> u64 {
        self.expected.expires_at
    }

    pub fn tenant_id(&self) -> &str {
        &self.expected.tenant_id
    }

    pub fn project_id(&self) -> &str {
        &self.expected.project_id
    }

    pub fn team_id(&self) -> &str {
        &self.expected.team_id
    }

    pub fn agent_id(&self) -> &str {
        &self.expected.agent_id
    }

    pub fn person_id(&self) -> &str {
        &self.expected.person_id
    }

    pub fn tool_call_id(&self) -> &str {
        &self.expected.tool_call_id
    }
}

/// Publishes and revokes `tool_decision` grants in `TEAM_TOOL_GRANTS`.
///
/// Only the trusted host owner constructs and drives this publisher. It is not
/// an unguarded client endpoint.
pub struct SessionToolGrantPublisher {
    tenant: TenantId,
    store: Authority,
}

impl SessionToolGrantPublisher {
    /// Opens the native `TEAM_TOOL_GRANTS` bucket and refuses an unsafe KV profile.
    ///
    /// Never creates or recreates the bucket.
    pub async fn open(js: &jetstream::Context, tenant: TenantId) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant,
            store: Authority::open(js, TEAM_TOOL_GRANTS).await?,
        })
    }

    fn bucket_created(&self) -> String {
        self.store.bucket().stream.cached_info().created.to_string()
    }

    async fn current_key(&self, receipt: &SessionToolGrantReceipt) -> Result<String, TeamServiceError> {
        receipt.expected.validate()?;
        if receipt.revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        if receipt.expected.tenant_id != self.tenant.value || receipt.bucket_created != self.bucket_created() {
            return Err(TeamServiceError::Conflict);
        }
        let key = super::grant_key_for_record(&receipt.expected)?;
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != receipt.revision || ToolGrantRecord::parse(&current.value)? != receipt.expected {
            return Err(TeamServiceError::Conflict);
        }
        Ok(key)
    }

    /// Issue a `tool_decision` grant only when the key is absent.
    ///
    /// A live grant, a deleted key under retained history, or a raced create is
    /// refused. Revision-zero CAS prevents delete/recreate ABA resurrection after
    /// host revoke. One-use Decider consume never deletes this grant.
    pub async fn issue(&self, grant: &TrustedSessionToolGrant) -> Result<SessionToolGrantReceipt, TeamServiceError> {
        grant.validate()?;
        if grant.scope.tenant_id != self.tenant.value {
            return Err(TeamServiceError::Denied);
        }
        let desired = ToolGrantRecord::from_trusted(grant)?;
        let key = grant_key(&grant.scope, &grant.person_id)?;
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if self.store.read(&key).await?.is_some() {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(SessionToolGrantReceipt {
                revision,
                bucket_created: self.bucket_created(),
                expected: desired,
            }),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Remove the grant only when the exact receipt still matches.
    ///
    /// Stale revision or mismatched identity fails closed without deleting a
    /// newer grant. Retained delete markers keep the reserved operation unique.
    pub async fn revoke(&self, receipt: &SessionToolGrantReceipt) -> Result<(), TeamServiceError> {
        let key = self.current_key(receipt).await?;
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(
            self.store.bucket(),
            &key,
            Some(receipt.revision),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests;
