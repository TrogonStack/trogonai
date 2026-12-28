//! Independent trusted Team Work admission limits (host-owned policy store).
//!
//! A trusted policy owner writes exact Team ceilings into the protected
//! `TEAM_WORK_LIMITS` bucket. Readers revalidate the native bucket profile on
//! every access and fail closed when a policy is missing, expired, mismatched,
//! or malformed. Zero `team_units` or `team_claims` explicitly freezes
//! admissions for that Team. Version 2 adds a required
//! `direct_messages_per_agent` ceiling; zero freezes new direct messages.
//! Version 1 policies have no direct-message gate. Version 3 retains the version 2
//! direct ceiling and adds `active_handoffs_per_agent`. Zero freezes
//! new automatic reservations. Versions 1 and 2 must not carry the handoff field.
//!
//! # Provisioning contract
//!
//! This store never creates or recreates the bucket. A trusted host using
//! administrative NATS credentials must:
//!
//! 1. Create the isolated, durable `TEAM_WORK_LIMITS` KV bucket with the same
//!    protected profile the reader refuses to open otherwise (file storage,
//!    no mirror/source/republish, no message TTL, no async persist, retained
//!    history, delete denied at the stream layer).
//! 2. Write one exact policy under the key `{hex(project)}.{hex(team)}`, where
//!    each segment is lowercase hex of the raw UTF-8 id bytes.
//! 3. Store only one of the versioned JSON shapes below. Policies carry
//!    ceilings only: no secret material, no wildcards (`*` / `>`), and no empty
//!    or control-bearing ids.
//!
//! Version 1 (no direct-message or handoff field; presence of either is invalid):
//!
//! ```json
//! {
//!   "version": 1,
//!   "tenant_id": "<tenant>",
//!   "project_id": "<project>",
//!   "team_id": "<team>",
//!   "team_units": 10,
//!   "team_claims": 4,
//!   "cumulative_units": 100,
//!   "delegations_per_agent": 4,
//!   "expires_at": 1735689600000
//! }
//! ```
//!
//! Version 2 (required `direct_messages_per_agent`; missing or null is invalid;
//! no handoff field):
//!
//! ```json
//! {
//!   "version": 2,
//!   "tenant_id": "<tenant>",
//!   "project_id": "<project>",
//!   "team_id": "<team>",
//!   "team_units": 10,
//!   "team_claims": 4,
//!   "cumulative_units": 100,
//!   "delegations_per_agent": 4,
//!   "direct_messages_per_agent": 2,
//!   "expires_at": 1735689600000
//! }
//! ```
//!
//! Version 3 (required `direct_messages_per_agent` and
//! `active_handoffs_per_agent`; both must be present and non-null):
//!
//! ```json
//! {
//!   "version": 3,
//!   "tenant_id": "<tenant>",
//!   "project_id": "<project>",
//!   "team_id": "<team>",
//!   "team_units": 10,
//!   "team_claims": 4,
//!   "cumulative_units": 100,
//!   "delegations_per_agent": 4,
//!   "direct_messages_per_agent": 2,
//!   "active_handoffs_per_agent": 1,
//!   "expires_at": 1735689600000
//! }
//! ```
//!
//! `expires_at` is an exclusive UTC deadline in milliseconds since the Unix
//! epoch. Publish uses revision-zero CAS for create and exact-revision CAS for
//! replacement (including when the live policy is already expired). There is
//! no delete path and no blind overwrite. A missing bucket is Denied (opt-in
//! authority absent); a backend outage or unsafe profile is Unavailable.
//! [`WorkLimits::publish`] writes only version 1 and refuses to replace a
//! newer policy. [`WorkLimits::publish_with_direct_limit`] writes version 2 and
//! may replace version 1 or 2, but not version 3.
//! [`WorkLimits::publish_with_handoff_limit`] writes version 3 and may replace
//! versions 1–3.

use async_nats::jetstream::{self, kv};
use serde::{Deserialize, Serialize};
use trogon_nats::jetstream::{JetStreamKeyValueUpdate, is_get_key_value_not_found};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{ProjectId, TenantId};

use crate::{
    authority::Authority,
    constants::{TEAM_WORK_LIMITS, VALUE_LIMIT, WORK_LIMIT_VERSION, WORK_LIMIT_VERSION_V2, WORK_LIMIT_VERSION_V3},
};

/// Trusted ceilings for one Team. Zero closes the corresponding admission path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkCeilings {
    pub team_units: u64,
    pub team_claims: u64,
    pub cumulative_units: u64,
    pub delegations_per_agent: u64,
}

/// Live Team Work admission ceilings resolved from `TEAM_WORK_LIMITS`.
///
/// `direct_messages_per_agent` is `None` for version 1 policies (no gate) and
/// `Some` for versions 2 and 3. `Some(0)` freezes new direct messages.
/// `active_handoffs_per_agent` is `None` for versions 1 and 2 (no gate) and
/// `Some` for version 3. `Some(0)` freezes new handoffs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkLimit {
    pub team_units: u64,
    pub team_claims: u64,
    pub cumulative_units: u64,
    pub delegations_per_agent: u64,
    pub direct_messages_per_agent: Option<u64>,
    pub active_handoffs_per_agent: Option<u64>,
    pub revision: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkLimitRecord {
    version: u64,
    tenant_id: String,
    project_id: String,
    team_id: String,
    team_units: u64,
    team_claims: u64,
    cumulative_units: u64,
    delegations_per_agent: u64,
    // Missing is valid only in v1. An explicit null must never turn a v2/v3
    // ceiling into an absent v1 field.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_u64_ceiling"
    )]
    direct_messages_per_agent: Option<u64>,
    // Missing is valid only in v1/v2. An explicit null must never turn a v3
    // ceiling into an absent earlier-version field.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "required_u64_ceiling"
    )]
    active_handoffs_per_agent: Option<u64>,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    expires_at: u64,
}

fn required_u64_ceiling<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(input).map(Some)
}

/// Versioned agent ceilings written by the publish helpers.
enum AgentCeilings {
    V1,
    V2 {
        direct_messages_per_agent: u64,
    },
    V3 {
        direct_messages_per_agent: u64,
        active_handoffs_per_agent: u64,
    },
}

/// Publishes and resolves Team Work admission limits in `TEAM_WORK_LIMITS`.
///
/// Opened against one tenant and project. Only the trusted host owner should
/// call [`Self::publish`] with administrative NATS credentials. It is not an
/// unguarded client endpoint.
pub struct WorkLimits {
    tenant: TenantId,
    project: ProjectId,
    store: Authority,
}

impl WorkLimits {
    /// Opens the native `TEAM_WORK_LIMITS` bucket and refuses an unsafe KV profile.
    ///
    /// Never creates or recreates the bucket. Absence is Denied; transport or
    /// profile failure is Unavailable.
    pub async fn open(js: &jetstream::Context, tenant: TenantId, project: ProjectId) -> Result<Self, TeamServiceError> {
        if !exact_id(&tenant.value) || !exact_id(&project.value) {
            return Err(TeamServiceError::InvalidInput);
        }
        match js.get_key_value(TEAM_WORK_LIMITS).await {
            Ok(_) => {}
            Err(error) if is_get_key_value_not_found(&error) => {
                return Err(TeamServiceError::Denied);
            }
            Err(_) => return Err(TeamServiceError::Unavailable),
        }
        Ok(Self {
            tenant,
            project,
            store: Authority::open(js, TEAM_WORK_LIMITS).await?,
        })
    }

    /// Resolve the live admission ceilings for an exact Team.
    ///
    /// Missing, expired, mismatched, or malformed policies deny access. A live
    /// policy with zero `team_units` or `team_claims` is returned as-is so the
    /// host can freeze admissions explicitly.
    pub async fn resolve(&self, team: &str, now_ms: u64) -> Result<WorkLimit, TeamServiceError> {
        if !exact_id(team) {
            return Err(TeamServiceError::InvalidInput);
        }
        let key = policy_key(&self.project.value, team);
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let record = WorkLimitRecord::parse(&entry.value)?;
        if record.tenant_id != self.tenant.value || record.project_id != self.project.value || record.team_id != team {
            return Err(TeamServiceError::Denied);
        }
        if record.expires_at <= now_ms {
            return Err(TeamServiceError::Denied);
        }
        Ok(WorkLimit {
            team_units: record.team_units,
            team_claims: record.team_claims,
            cumulative_units: record.cumulative_units,
            delegations_per_agent: record.delegations_per_agent,
            direct_messages_per_agent: record.direct_messages_per_agent,
            active_handoffs_per_agent: record.active_handoffs_per_agent,
            revision: entry.revision,
            expires_at: record.expires_at,
        })
    }

    /// Publish a version 1 policy. This cannot downgrade a newer policy.
    ///
    /// `expected_revision == 0` creates only when the key has no retained
    /// history. A positive revision replaces that exact revision even when the
    /// live policy is expired. Wrong revisions conflict; wildcards are refused.
    pub async fn publish(
        &self,
        team: &str,
        ceilings: WorkCeilings,
        expires_at: u64,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        self.publish_policy(team, ceilings, AgentCeilings::V1, expires_at, expected_revision)
            .await
    }

    /// Create or rotate a version 2 policy, including an upgrade from version 1.
    /// Hosts with direct limits enabled require this ceiling for new named sends.
    /// This cannot downgrade a version 3 policy.
    pub async fn publish_with_direct_limit(
        &self,
        team: &str,
        ceilings: WorkCeilings,
        direct_messages_per_agent: u64,
        expires_at: u64,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        self.publish_policy(
            team,
            ceilings,
            AgentCeilings::V2 {
                direct_messages_per_agent,
            },
            expires_at,
            expected_revision,
        )
        .await
    }

    /// Create or rotate a version 3 policy, including an upgrade from version 1 or 2.
    /// Hosts with handoff limits enabled require both agent ceilings.
    pub async fn publish_with_handoff_limit(
        &self,
        team: &str,
        ceilings: WorkCeilings,
        direct_messages_per_agent: u64,
        active_handoffs_per_agent: u64,
        expires_at: u64,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        self.publish_policy(
            team,
            ceilings,
            AgentCeilings::V3 {
                direct_messages_per_agent,
                active_handoffs_per_agent,
            },
            expires_at,
            expected_revision,
        )
        .await
    }

    async fn publish_policy(
        &self,
        team: &str,
        ceilings: WorkCeilings,
        agent: AgentCeilings,
        expires_at: u64,
        expected_revision: u64,
    ) -> Result<u64, TeamServiceError> {
        if !exact_id(team) || expires_at == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let (version, direct_messages_per_agent, active_handoffs_per_agent) = match agent {
            AgentCeilings::V1 => (WORK_LIMIT_VERSION, None, None),
            AgentCeilings::V2 {
                direct_messages_per_agent,
            } => (WORK_LIMIT_VERSION_V2, Some(direct_messages_per_agent), None),
            AgentCeilings::V3 {
                direct_messages_per_agent,
                active_handoffs_per_agent,
            } => (
                WORK_LIMIT_VERSION_V3,
                Some(direct_messages_per_agent),
                Some(active_handoffs_per_agent),
            ),
        };
        let desired = WorkLimitRecord {
            version,
            direct_messages_per_agent,
            active_handoffs_per_agent,
            tenant_id: self.tenant.value.clone(),
            project_id: self.project.value.clone(),
            team_id: team.to_owned(),
            team_units: ceilings.team_units,
            team_claims: ceilings.team_claims,
            cumulative_units: ceilings.cumulative_units,
            delegations_per_agent: ceilings.delegations_per_agent,
            expires_at,
        };
        desired.validate()?;
        let key = policy_key(&self.project.value, team);
        let payload = desired.encode()?;
        if payload.len() > VALUE_LIMIT {
            return Err(TeamServiceError::InvalidInput);
        }

        match self.store.read(&key).await? {
            None if expected_revision == 0 => {}
            None => return Err(TeamServiceError::NotFound),
            Some(current) if current.revision != expected_revision => return Err(TeamServiceError::Conflict),
            Some(current) => {
                // Expired records can rotate, foreign scopes cannot.
                let old = WorkLimitRecord::parse(&current.value)?;
                if old.version > desired.version
                    || old.tenant_id != desired.tenant_id
                    || old.project_id != desired.project_id
                    || old.team_id != desired.team_id
                {
                    return Err(TeamServiceError::Denied);
                }
            }
        }
        JetStreamKeyValueUpdate::update(self.store.bucket(), &key, payload.into(), expected_revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => TeamServiceError::Conflict,
                _ => TeamServiceError::Unavailable,
            })
    }
}

impl WorkLimitRecord {
    fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if !matches!(
            (
                self.version,
                self.direct_messages_per_agent,
                self.active_handoffs_per_agent
            ),
            (WORK_LIMIT_VERSION, None, None)
                | (WORK_LIMIT_VERSION_V2, Some(_), None)
                | (WORK_LIMIT_VERSION_V3, Some(_), Some(_))
        ) || self.expires_at == 0
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

fn policy_key(project: &str, team: &str) -> String {
    format!("{}.{}", hex::encode(project), hex::encode(team))
}

/// Exact ids only. Empty, control, and NATS wildcard tokens are refused.
fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
