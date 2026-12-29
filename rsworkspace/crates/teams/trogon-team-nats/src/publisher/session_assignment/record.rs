use serde::{Deserialize, Serialize};
use trogon_team_service::TeamServiceError;

use super::{ReadyAttemptPin, VerifiedBrokerAccount};
use crate::constants::{SESSION_ASSIGNMENT_EXCLUSIVE_VERSION, SESSION_ASSIGNMENT_SPLIT_VERSION};
use crate::publisher::{TrustedTeamSessionRuntime, VerifiedTeamSessionPlan};

/// Trusted Session assignment written into `TEAM_SESSION_ASSIGNMENTS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionAssignmentRecord {
    pub version: u64,
    pub broker_account: String,
    pub namespace: String,
    pub session_id: String,
    pub attempt_id: String,
    pub start_digest: String,
    pub plan_digest: String,
    pub configuration_digest: String,
    pub project_id: String,
    pub agent_id: String,
    pub agent_revision: u64,
    /// Exclusive UTC deadline in milliseconds since the Unix epoch.
    pub expires_at_ms: u64,
    pub tenant_id: String,
    pub team_id: String,
    pub installation_id: String,
    pub native_session_id: String,
    pub caller_id: String,
    pub collaboration_ref: String,
}

impl SessionAssignmentRecord {
    pub(super) fn from_verified(
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
        runtime: &TrustedTeamSessionRuntime,
        expires_at_ms: u64,
    ) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: SESSION_ASSIGNMENT_SPLIT_VERSION,
            broker_account: broker.as_str().to_owned(),
            namespace: plan.namespace().to_owned(),
            session_id: plan.session_id().to_owned(),
            attempt_id: launch.attempt_id().to_owned(),
            start_digest: hex::encode(launch.start_digest()),
            plan_digest: hex::encode(plan.plan_digest()),
            configuration_digest: hex::encode(plan.configuration_digest()),
            project_id: plan.project_id().to_owned(),
            agent_id: plan.agent_id().to_owned(),
            agent_revision: plan.agent_revision(),
            expires_at_ms,
            tenant_id: runtime.tenant_id.clone(),
            team_id: runtime.team_id.clone(),
            installation_id: runtime.installation_id.clone(),
            native_session_id: runtime.native_session_id.clone(),
            caller_id: runtime.caller_id.clone(),
            collaboration_ref: runtime.collaboration_ref.clone(),
        };
        record.validate()?;
        Ok(record)
    }

    pub(super) fn into_exclusive(mut self) -> Self {
        self.version = SESSION_ASSIGNMENT_EXCLUSIVE_VERSION;
        self
    }

    pub(in crate::publisher) fn is_exclusive(&self) -> bool {
        self.version == SESSION_ASSIGNMENT_EXCLUSIVE_VERSION
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    pub(crate) fn matches_pins(
        &self,
        plan: &impl VerifiedTeamSessionPlan,
        broker: &VerifiedBrokerAccount,
        launch: &ReadyAttemptPin,
    ) -> bool {
        self.broker_account == broker.as_str()
            && self.namespace == plan.namespace()
            && self.session_id == plan.session_id()
            && self.attempt_id == launch.attempt_id()
            && self.start_digest == hex::encode(launch.start_digest())
            && self.plan_digest == hex::encode(plan.plan_digest())
            && self.configuration_digest == hex::encode(plan.configuration_digest())
            && self.project_id == plan.project_id()
            && self.agent_id == plan.agent_id()
            && self.agent_revision == plan.agent_revision()
    }

    pub(crate) fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_at_ms <= now_ms
    }

    pub(in crate::publisher) fn runtime(&self) -> TrustedTeamSessionRuntime {
        TrustedTeamSessionRuntime {
            tenant_id: self.tenant_id.clone(),
            team_id: self.team_id.clone(),
            installation_id: self.installation_id.clone(),
            native_session_id: self.native_session_id.clone(),
            caller_id: self.caller_id.clone(),
            collaboration_ref: self.collaboration_ref.clone(),
        }
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        if !matches!(
            self.version,
            SESSION_ASSIGNMENT_SPLIT_VERSION | SESSION_ASSIGNMENT_EXCLUSIVE_VERSION
        ) || self.agent_revision == 0
            || self.expires_at_ms == 0
            || self.broker_account.is_empty()
            || self.namespace.is_empty()
            || self.session_id.is_empty()
            || self.attempt_id.is_empty()
            || !is_sha256_hex(&self.start_digest)
            || !is_sha256_hex(&self.plan_digest)
            || !is_sha256_hex(&self.configuration_digest)
            || self.project_id.is_empty()
            || self.agent_id.is_empty()
            || self.tenant_id.is_empty()
            || self.team_id.is_empty()
            || self.installation_id.is_empty()
            || self.native_session_id.is_empty()
            || self.caller_id.is_empty()
            || self.collaboration_ref.is_empty()
        {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(())
    }
}

pub(in crate::publisher) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
