//! Independent person grant for signed Session review input.
//!
//! [`SessionInputGrants`] only reads live authority from the protected
//! `TEAM_INPUT_GRANTS` bucket. Project administrator membership and an active
//! managed Session remain separate checks performed later by the Team RPC
//! surface; a grant here never substitutes for either.
//!
//! # Provisioning contract
//!
//! This reader never creates, rotates, or revokes grants and never provisions
//! the bucket. A trusted host-owned publisher using [`SessionInputGrantPublisher`] must:
//!
//! 1. Create the isolated, durable `TEAM_INPUT_GRANTS` KV bucket with the same
//!    protected profile this reader refuses to open otherwise (file storage, no
//!    mirror/source/republish, no message TTL, no async persist, retained
//!    history, delete denied at the stream layer).
//! 2. Write one exact grant under the key
//!    `{hex(project)}.{hex(team)}.{hex(agent)}.{hex(person)}`, where each
//!    segment is lowercase hex of the raw UTF-8 id bytes.
//! 3. Store only the versioned JSON below. Grants carry identity and purpose
//!    only: no secret material, no wildcards (`*` / `>`), and no empty or
//!    control-bearing ids.
//!
//! ```json
//! {
//!   "version": 1,
//!   "tenant_id": "<tenant>",
//!   "project_id": "<project>",
//!   "team_id": "<team>",
//!   "agent_id": "<agent>",
//!   "person_id": "<person>",
//!   "purpose": "review_focus",
//!   "expires_at": 1735689600000
//! }
//! ```
//!
//! `expires_at` is an exclusive UTC deadline in milliseconds since the Unix
//! epoch. Revocation deletes the live Put for that key; retained history must
//! not resurrect authority.

mod publisher;

pub use publisher::{SessionInputGrantPublisher, SessionInputGrantReceipt, TrustedSessionInputGrant};

use std::time::{SystemTime, UNIX_EPOCH};

use async_nats::jetstream;
use serde::{Deserialize, Serialize};
use trogon_decider_runtime::PrincipalKind;
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::TenantId;

use crate::authority::Authority;

use crate::constants::{INPUT_GRANT_VERSION, PURPOSE_REVIEW_FOCUS, TEAM_INPUT_GRANTS};

/// Reads live person grants that authorize signed human review input.
///
/// Opened against one tenant. Every [`Self::require`] call revalidates the
/// protected bucket profile and fails closed when the grant is missing,
/// revoked, expired, malformed, or scoped to a different identity.
pub struct SessionInputGrants {
    tenant: TenantId,
    store: Authority,
}

/// Trusted input grant written into `TEAM_INPUT_GRANTS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputGrantRecord {
    version: u64,
    tenant_id: String,
    project_id: String,
    team_id: String,
    agent_id: String,
    person_id: String,
    purpose: String,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    expires_at: u64,
}

impl SessionInputGrants {
    /// Opens the native `TEAM_INPUT_GRANTS` bucket and refuses an unsafe KV profile.
    pub async fn open(js: &jetstream::Context, tenant: TenantId) -> Result<Self, TeamServiceError> {
        if tenant.value.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            tenant,
            store: Authority::open(js, TEAM_INPUT_GRANTS).await?,
        })
    }

    /// Require a live `review_focus` grant for this signed Person and exact scope.
    ///
    /// Tenant is pinned to both the opened reader and the caller's authenticated
    /// tenant, then compared to the stored record. Only [`PrincipalKind::Person`]
    /// callers succeed. Missing, revoked, expired, mismatched, or malformed
    /// grants deny access.
    pub async fn require(
        &self,
        caller: &TeamCaller,
        project: &str,
        team: &str,
        agent: &str,
    ) -> Result<(), TeamServiceError> {
        if !exact_id(project) || !exact_id(team) || !exact_id(agent) {
            return Err(TeamServiceError::InvalidInput);
        }
        if caller.tenant() != &self.tenant {
            return Err(TeamServiceError::Denied);
        }
        if caller.principal().kind() != PrincipalKind::Person {
            return Err(TeamServiceError::Denied);
        }
        let person = caller.principal().id().as_str();
        if !exact_id(person) {
            return Err(TeamServiceError::InvalidInput);
        }

        let key = grant_key(project, team, agent, person);
        let entry = self.store.read(&key).await?.ok_or(TeamServiceError::Denied)?;
        let record = InputGrantRecord::parse(&entry.value)?;
        if record.tenant_id != self.tenant.value
            || record.project_id != project
            || record.team_id != team
            || record.agent_id != agent
            || record.person_id != person
            || record.purpose != PURPOSE_REVIEW_FOCUS
        {
            return Err(TeamServiceError::Denied);
        }
        if record.expires_at <= unix_now_ms()? {
            return Err(TeamServiceError::Denied);
        }
        Ok(())
    }
}

impl InputGrantRecord {
    fn from_trusted(grant: &TrustedSessionInputGrant) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: INPUT_GRANT_VERSION,
            tenant_id: grant.tenant_id.clone(),
            project_id: grant.project_id.clone(),
            team_id: grant.team_id.clone(),
            agent_id: grant.agent_id.clone(),
            person_id: grant.person_id.clone(),
            purpose: PURPOSE_REVIEW_FOCUS.into(),
            expires_at: grant.expires_at,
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
        if self.version != INPUT_GRANT_VERSION
            || self.purpose != PURPOSE_REVIEW_FOCUS
            || self.expires_at == 0
            || !exact_id(&self.tenant_id)
            || !exact_id(&self.project_id)
            || !exact_id(&self.team_id)
            || !exact_id(&self.agent_id)
            || !exact_id(&self.person_id)
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }

    fn matches_identity(&self, grant: &TrustedSessionInputGrant) -> bool {
        self.tenant_id == grant.tenant_id
            && self.project_id == grant.project_id
            && self.team_id == grant.team_id
            && self.agent_id == grant.agent_id
            && self.person_id == grant.person_id
    }
}

pub(crate) fn grant_key(project: &str, team: &str, agent: &str, person: &str) -> String {
    format!(
        "{}.{}.{}.{}",
        hex::encode(project),
        hex::encode(team),
        hex::encode(agent),
        hex::encode(person)
    )
}

fn unix_now_ms() -> Result<u64, TeamServiceError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TeamServiceError::Unavailable)
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).map_err(|_| TeamServiceError::Unavailable))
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
