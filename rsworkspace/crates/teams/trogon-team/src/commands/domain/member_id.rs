use trogonai_proto::teams::AgentId;

use super::super::TeamError;

/// An existing Agent's opaque identifier. Admission verifies the Agent before deciding.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberId(AgentId);

impl TryFrom<AgentId> for MemberId {
    type Error = TeamError;

    fn try_from(id: AgentId) -> Result<Self, Self::Error> {
        if id.value.is_empty() {
            return Err(TeamError::InvalidMember);
        }
        Ok(Self(id))
    }
}

impl AsRef<AgentId> for MemberId {
    fn as_ref(&self) -> &AgentId {
        &self.0
    }
}
