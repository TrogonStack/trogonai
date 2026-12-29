use serde::{Deserialize, Serialize};
use trogon_team_service::TeamServiceError;

use super::session_assignment::{SessionAssignmentRecord, is_sha256_hex};

use super::{TrustedTeamSessionRuntime, VerifiedTeamSessionPlan};

/// An exclusive claim on independently issued inventory. A legacy publisher
/// must never confirm this record and obtain its revocation receipt.
pub(super) const CLAIMED_BINDING_VERSION: u64 = 3;

/// Trusted Session owner record written into `TEAM_SESSIONS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionOwnerRecord {
    pub version: u64,
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: String,
    pub session_id: String,
    pub agent_revision: u64,
    pub collaboration_ref: String,
    pub installation_id: String,
    pub native_session_id: String,
    pub caller_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AssignmentPin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssignmentPin {
    pub revision: u64,
    pub broker_account: String,
    pub namespace: String,
    pub attempt_id: String,
    pub start_digest: String,
    pub plan_digest: String,
    pub configuration_digest: String,
    pub expires_at_ms: u64,
}

impl AssignmentPin {
    fn new(assignment: &SessionAssignmentRecord, revision: u64) -> Self {
        Self {
            revision,
            broker_account: assignment.broker_account.clone(),
            namespace: assignment.namespace.clone(),
            attempt_id: assignment.attempt_id.clone(),
            start_digest: assignment.start_digest.clone(),
            plan_digest: assignment.plan_digest.clone(),
            configuration_digest: assignment.configuration_digest.clone(),
            expires_at_ms: assignment.expires_at_ms,
        }
    }
}

impl SessionOwnerRecord {
    pub(super) fn from_verified(
        plan: &impl VerifiedTeamSessionPlan,
        runtime: &TrustedTeamSessionRuntime,
    ) -> Result<Self, TeamServiceError> {
        let record = Self {
            version: 1,
            tenant_id: runtime.tenant_id.clone(),
            project_id: plan.project_id().to_owned(),
            team_id: runtime.team_id.clone(),
            agent_id: plan.agent_id().to_owned(),
            session_id: plan.session_id().to_owned(),
            agent_revision: plan.agent_revision(),
            collaboration_ref: runtime.collaboration_ref.clone(),
            installation_id: runtime.installation_id.clone(),
            native_session_id: runtime.native_session_id.clone(),
            caller_id: runtime.caller_id.clone(),
            assignment: None,
        };
        record.validate()?;
        Ok(record)
    }

    pub(super) fn from_assignment(
        plan: &impl VerifiedTeamSessionPlan,
        assignment: &SessionAssignmentRecord,
        assignment_revision: u64,
    ) -> Result<Self, TeamServiceError> {
        if assignment_revision == 0 {
            return Err(TeamServiceError::InvalidInput);
        }
        let record = Self {
            version: 2,
            tenant_id: assignment.tenant_id.clone(),
            project_id: plan.project_id().to_owned(),
            team_id: assignment.team_id.clone(),
            agent_id: plan.agent_id().to_owned(),
            session_id: plan.session_id().to_owned(),
            agent_revision: plan.agent_revision(),
            collaboration_ref: assignment.collaboration_ref.clone(),
            installation_id: assignment.installation_id.clone(),
            native_session_id: assignment.native_session_id.clone(),
            caller_id: assignment.caller_id.clone(),
            assignment: Some(AssignmentPin::new(assignment, assignment_revision)),
        };
        record.validate()?;
        Ok(record)
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, TeamServiceError> {
        let record: Self = serde_json::from_slice(bytes).map_err(|_| TeamServiceError::InvalidInput)?;
        record.validate()?;
        Ok(record)
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, TeamServiceError> {
        serde_json::to_vec(self).map_err(|_| TeamServiceError::Unavailable)
    }

    pub(crate) fn matches_assignment(&self, assignment: &SessionAssignmentRecord) -> bool {
        if self.version == CLAIMED_BINDING_VERSION && assignment.is_exclusive() {
            return false;
        }
        self.assignment
            .as_ref()
            .is_some_and(|pin| *pin == AssignmentPin::new(assignment, pin.revision))
            && self.session_id == assignment.session_id
            && self.project_id == assignment.project_id
            && self.agent_id == assignment.agent_id
            && self.agent_revision == assignment.agent_revision
            && self.tenant_id == assignment.tenant_id
            && self.team_id == assignment.team_id
            && self.installation_id == assignment.installation_id
            && self.native_session_id == assignment.native_session_id
            && self.caller_id == assignment.caller_id
            && self.collaboration_ref == assignment.collaboration_ref
    }

    fn validate(&self) -> Result<(), TeamServiceError> {
        let common_ok = self.agent_revision != 0
            && !self.tenant_id.is_empty()
            && !self.project_id.is_empty()
            && !self.team_id.is_empty()
            && !self.agent_id.is_empty()
            && !self.session_id.is_empty()
            && !self.collaboration_ref.is_empty()
            && !self.installation_id.is_empty()
            && !self.native_session_id.is_empty()
            && !self.caller_id.is_empty();
        match (self.version, &self.assignment) {
            (1, None) if common_ok => Ok(()),
            (2 | CLAIMED_BINDING_VERSION, Some(pin))
                if common_ok
                    && pin.revision > 0
                    && pin.expires_at_ms > 0
                    && is_sha256_hex(&pin.start_digest)
                    && is_sha256_hex(&pin.plan_digest)
                    && is_sha256_hex(&pin.configuration_digest)
                    && !pin.broker_account.is_empty()
                    && !pin.namespace.is_empty()
                    && !pin.attempt_id.is_empty() =>
            {
                Ok(())
            }
            _ => Err(TeamServiceError::InvalidInput),
        }
    }
}
