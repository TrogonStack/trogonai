//! Trusted publisher for Session `review_focus` input grants.
//!
//! Only the host-owned policy writer constructs and drives this publisher. It
//! never creates the `TEAM_INPUT_GRANTS` bucket and never authorizes a person
//! by itself: Project Admin membership and a live managed Session remain
//! separate checks on every use.

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::TenantId;

use super::{InputGrantRecord, TEAM_INPUT_GRANTS, exact_id, grant_key, unix_now_ms};
use crate::{authority::Authority, constants::VALUE_LIMIT};

/// Effective `review_focus` grant facts only the trusted publisher may supply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedSessionInputGrant {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub person_id: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at: u64,
}

impl TrustedSessionInputGrant {
    /// Refuse empty, wildcard, or non-future exclusive deadlines.
    pub fn validate(&self) -> Result<(), TeamServiceError> {
        if !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
            || !exact_id(&self.agent_id)
            || !exact_id(&self.person_id)
            || self.expires_at == 0
        {
            return Err(TeamServiceError::InvalidInput);
        }
        if self.expires_at <= unix_now_ms()? {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

/// Exact issuance receipt required for CAS replace, renew, and revoke.
/// Store only in the trusted publisher's database. A restored receipt
/// is compared to current authority before any mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInputGrantReceipt {
    revision: u64,
    bucket_created: String,
    expected: InputGrantRecord,
}

impl SessionInputGrantReceipt {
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
}

/// Publishes, renews, and revokes `review_focus` grants in `TEAM_INPUT_GRANTS`.
///
/// Only the trusted host owner constructs and drives this publisher. It is not
/// an unguarded client endpoint.
pub struct SessionInputGrantPublisher {
    tenant: TenantId,
    store: Authority,
}

impl SessionInputGrantPublisher {
    /// Opens the native `TEAM_INPUT_GRANTS` bucket and refuses an unsafe KV profile.
    ///
    /// Never creates or recreates the bucket.
    pub async fn open(js: &jetstream::Context, tenant: TenantId) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant,
            store: Authority::open(js, TEAM_INPUT_GRANTS).await?,
        })
    }

    fn bucket_created(&self) -> String {
        self.store.bucket().stream.cached_info().created.to_string()
    }

    async fn current_key(&self, receipt: &SessionInputGrantReceipt) -> Result<String, TeamServiceError> {
        receipt.expected.validate()?;
        if receipt.revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        if receipt.expected.tenant_id != self.tenant.value || receipt.bucket_created != self.bucket_created() {
            return Err(TeamServiceError::Conflict);
        }
        let key = grant_key(
            &receipt.expected.project_id,
            &receipt.expected.team_id,
            &receipt.expected.agent_id,
            &receipt.expected.person_id,
        );
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != receipt.revision || InputGrantRecord::parse(&current.value)? != receipt.expected {
            return Err(TeamServiceError::Conflict);
        }
        Ok(key)
    }

    /// Recover a lost receipt only if every fact, including the deadline,
    /// still matches the current record. Expired grants can be reconciled
    /// and revoked without authorizing a reader.
    pub async fn check(&self, grant: &TrustedSessionInputGrant) -> Result<SessionInputGrantReceipt, TeamServiceError> {
        let desired = InputGrantRecord::from_trusted(grant)?;
        if desired.tenant_id != self.tenant.value {
            return Err(TeamServiceError::Denied);
        }
        let key = grant_key(
            &desired.project_id,
            &desired.team_id,
            &desired.agent_id,
            &desired.person_id,
        );
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        if InputGrantRecord::parse(&current.value)? != desired {
            return Err(TeamServiceError::Conflict);
        }
        Ok(SessionInputGrantReceipt {
            revision: current.revision,
            bucket_created: self.bucket_created(),
            expected: desired,
        })
    }

    /// Issue a `review_focus` grant only when the key is absent.
    ///
    /// A live grant, a deleted key under retained history, or a raced create is
    /// refused. Revision-zero CAS prevents delete/recreate ABA resurrection.
    pub async fn issue(&self, grant: &TrustedSessionInputGrant) -> Result<SessionInputGrantReceipt, TeamServiceError> {
        grant.validate()?;
        if grant.tenant_id != self.tenant.value {
            return Err(TeamServiceError::Denied);
        }
        let desired = InputGrantRecord::from_trusted(grant)?;
        let key = grant_key(
            &desired.project_id,
            &desired.team_id,
            &desired.agent_id,
            &desired.person_id,
        );
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if self.store.read(&key).await?.is_some() {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(SessionInputGrantReceipt {
                revision,
                bucket_created: self.bucket_created(),
                expected: desired,
            }),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Replace or renew a live grant only when the exact receipt still matches.
    ///
    /// Identity scope is fixed to the receipt. Only a matching revision and
    /// payload may advance `expires_at`.
    pub async fn replace(
        &self,
        receipt: &SessionInputGrantReceipt,
        next: &TrustedSessionInputGrant,
    ) -> Result<SessionInputGrantReceipt, TeamServiceError> {
        next.validate()?;
        if !receipt.expected.matches_identity(next) {
            return Err(TeamServiceError::InvalidInput);
        }
        let desired = InputGrantRecord::from_trusted(next)?;
        let key = self.current_key(receipt).await?;
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        let revision = JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), receipt.revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
                _ => TeamServiceError::Unavailable,
            })?;
        Ok(SessionInputGrantReceipt {
            revision,
            bucket_created: self.bucket_created(),
            expected: desired,
        })
    }

    /// Remove the grant only when the exact receipt still matches.
    ///
    /// Stale revision or mismatched identity fails closed without deleting a
    /// newer grant.
    pub async fn revoke(&self, receipt: &SessionInputGrantReceipt) -> Result<(), TeamServiceError> {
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
