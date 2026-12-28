//! Trusted standing private-offer authorizations (host-owned policy publisher).
//!
//! A trusted policy owner writes exact sender/recipient/role scopes into the
//! protected `TEAM_PRIVATE_OFFER_POLICIES` bucket. Publishing confirms only
//! an exact match. Rotation requires the current revision and policy.
//! Neither operation can revive a revoked key.

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{JetStreamKeyValueDeleteExpectRevision, JetStreamKeyValueUpdate};
use trogon_team_service::TeamServiceError;

use crate::{
    authority::Authority,
    constants::{TEAM_PRIVATE_OFFER_POLICIES, VALUE_LIMIT},
};

/// Exact private-offer standing scope. Every segment is required; wildcards are refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateOfferScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub sender_agent_id: String,
    pub recipient_agent_id: String,
    pub role_id: String,
}

/// Standing private-offer authorization published by the trusted policy owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateOfferPolicy {
    pub scope: PrivateOfferScope,
    pub sender_revision: u64,
    pub recipient_revision: u64,
    pub max_budget: u64,
    /// Exact required capability set. Must already be strictly sorted and unique.
    pub required_capabilities: Vec<String>,
    pub valid_from_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateOfferPolicyRecord {
    version: u64,
    #[serde(flatten)]
    policy: PrivateOfferPolicy,
}

/// Publishes, rotates, and revokes standing private-offer policies in `TEAM_PRIVATE_OFFER_POLICIES`.
///
/// Only the trusted host owner constructs and drives this publisher. It is not an
/// unguarded client endpoint.
pub struct PrivateOfferPolicies {
    store: Authority,
}

impl PrivateOfferPolicies {
    /// Opens the native `TEAM_PRIVATE_OFFER_POLICIES` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context) -> Result<Self, TeamServiceError> {
        Ok(Self {
            store: Authority::open(js, TEAM_PRIVATE_OFFER_POLICIES).await?,
        })
    }

    /// Create or confirm the standing policy. Exact same payload is idempotent.
    /// A different payload, or a revoked key, is refused.
    pub async fn publish(&self, policy: &PrivateOfferPolicy) -> Result<u64, TeamServiceError> {
        let desired = PrivateOfferPolicyRecord::from_policy(policy)?;
        let key = policy_key(&desired.policy.scope);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        if let Some(current) = self.store.read(&key).await? {
            return confirm(current, &desired);
        }
        // Revision zero excludes deleted keys too. KV create would silently
        // resurrect a revoked standing authorization under retained history.
        match JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), 0).await {
            Ok(revision) => Ok(revision),
            Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {
                let current = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
                confirm(current, &desired)
            }
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Remove the policy only when the observed record still matches and the revision holds.
    pub async fn revoke(&self, policy: &PrivateOfferPolicy, expected_revision: u64) -> Result<(), TeamServiceError> {
        if expected_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected = PrivateOfferPolicyRecord::from_policy(policy)?;
        let key = policy_key(&expected.policy.scope);
        let Some(current) = self.store.read(&key).await? else {
            return Err(TeamServiceError::NotFound);
        };
        if current.revision != expected_revision || PrivateOfferPolicyRecord::parse(&current.value)? != expected {
            return Err(TeamServiceError::Conflict);
        }
        match JetStreamKeyValueDeleteExpectRevision::delete_expect_revision(
            self.store.bucket(),
            &key,
            Some(expected_revision),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == kv::DeleteErrorKind::WrongLastRevision => Err(TeamServiceError::Conflict),
            Err(_) => Err(TeamServiceError::Unavailable),
        }
    }

    /// Replace a live standing policy only when the observed record still matches.
    ///
    /// The replacement must keep the same scope and strictly advance `valid_from_ms`.
    /// A missing or revoked key is refused, and a revision conflict is not retried.
    pub async fn rotate(
        &self,
        expected: &PrivateOfferPolicy,
        expected_revision: u64,
        replacement: &PrivateOfferPolicy,
    ) -> Result<u64, TeamServiceError> {
        if expected_revision == 0 || expected.scope != replacement.scope {
            return Err(TeamServiceError::InvalidInput);
        }
        if replacement.valid_from_ms <= expected.valid_from_ms {
            return Err(TeamServiceError::InvalidInput);
        }
        let expected_record = PrivateOfferPolicyRecord::from_policy(expected)?;
        let desired = PrivateOfferPolicyRecord::from_policy(replacement)?;
        let key = policy_key(&expected_record.policy.scope);
        let current = self.store.read(&key).await?.ok_or(TeamServiceError::NotFound)?;
        if current.revision != expected_revision || PrivateOfferPolicyRecord::parse(&current.value)? != expected_record
        {
            return Err(TeamServiceError::Conflict);
        }
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }
        JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), expected_revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
                _ => TeamServiceError::Unavailable,
            })
    }

    /// Read the live standing policy for an exact scope, if present.
    pub async fn get(&self, scope: &PrivateOfferScope) -> Result<Option<(u64, PrivateOfferPolicy)>, TeamServiceError> {
        self.read(scope, None).await
    }

    /// Only the current policy can authorize an offer. An earlier request
    /// cannot gain permission from a later write with a backdated window.
    pub async fn for_request(
        &self,
        scope: &PrivateOfferScope,
        accepted_at: std::time::SystemTime,
    ) -> Result<Option<(u64, PrivateOfferPolicy)>, TeamServiceError> {
        self.read(scope, Some(accepted_at)).await
    }

    async fn read(
        &self,
        scope: &PrivateOfferScope,
        accepted_at: Option<std::time::SystemTime>,
    ) -> Result<Option<(u64, PrivateOfferPolicy)>, TeamServiceError> {
        scope.validate()?;
        let key = policy_key(scope);
        let Some(entry) = self.store.read(&key).await? else {
            return Ok(None);
        };
        let record = PrivateOfferPolicyRecord::parse(&entry.value)?;
        if &record.policy.scope != scope {
            return Err(TeamServiceError::Denied);
        }
        if accepted_at.is_some_and(|accepted| accepted < std::time::SystemTime::from(entry.created)) {
            return Ok(None);
        }
        Ok(Some((entry.revision, record.policy)))
    }
}

impl PrivateOfferScope {
    fn validate(&self) -> Result<(), TeamServiceError> {
        if !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
            || !exact_id(&self.sender_agent_id)
            || !exact_id(&self.recipient_agent_id)
            || !exact_id(&self.role_id)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

impl PrivateOfferPolicy {
    fn validate(&self) -> Result<(), TeamServiceError> {
        self.scope.validate()?;
        if self.sender_revision == 0
            || self.scope.sender_agent_id == self.scope.recipient_agent_id
            || self.max_budget == 0
            || self.required_capabilities.len() > 16
            || self.recipient_revision == 0
            || self.expires_at_ms <= self.valid_from_ms
            || self
                .required_capabilities
                .iter()
                .any(|capability| !exact_id(capability))
            || self.required_capabilities.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

impl PrivateOfferPolicyRecord {
    fn from_policy(policy: &PrivateOfferPolicy) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: 1,
            policy: policy.clone(),
        };
        record.validate()?;
        Ok(record)
    }

    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if self.version != 1 {
            return Err(TeamServiceError::InvalidInput);
        }
        self.policy.validate()
    }
}

fn confirm(current: kv::Entry, desired: &PrivateOfferPolicyRecord) -> Result<u64, TeamServiceError> {
    if &PrivateOfferPolicyRecord::parse(&current.value)? != desired {
        return Err(TeamServiceError::Denied);
    }
    Ok(current.revision)
}

fn policy_key(scope: &PrivateOfferScope) -> String {
    format!(
        "{}.{}.{}.{}.{}.{}",
        hex::encode(&scope.tenant_id),
        hex::encode(&scope.project_id),
        hex::encode(&scope.team_id),
        hex::encode(&scope.sender_agent_id),
        hex::encode(&scope.recipient_agent_id),
        hex::encode(&scope.role_id)
    )
}

/// Standing scopes are exact ids only. Empty, control, and NATS wildcard tokens are refused.
fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
