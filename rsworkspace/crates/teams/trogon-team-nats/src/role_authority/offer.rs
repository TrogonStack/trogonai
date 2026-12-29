//! An advertised skill limits a policy grant. It never creates one.

use std::collections::BTreeSet;

use buffa::Message;
use trogon_session_plan::{AgentConfigurationArtifactReadError, wire::agent::AgentConfiguration};
use trogon_team_service::TeamServiceError;

// A bad pin disqualifies just this candidate. A shared storage failure must
// stop selection because no candidate's evidence can be trusted.
pub(super) fn read_error(error: AgentConfigurationArtifactReadError) -> TeamServiceError {
    match error {
        AgentConfigurationArtifactReadError::Store(_) => TeamServiceError::Unavailable,
        AgentConfigurationArtifactReadError::NotFound
        | AgentConfigurationArtifactReadError::InvalidReference
        | AgentConfigurationArtifactReadError::Malformed
        | AgentConfigurationArtifactReadError::DigestMismatch
        | AgentConfigurationArtifactReadError::Ambiguous => TeamServiceError::Denied,
    }
}

pub(super) fn require_skills(bytes: &[u8], requested: &[String]) -> Result<(), TeamServiceError> {
    let configuration = AgentConfiguration::decode_from_slice(bytes).map_err(|_| TeamServiceError::Denied)?;
    let interface = configuration.interface.as_option().ok_or(TeamServiceError::Denied)?;
    let mut offered = BTreeSet::new();
    for skill in &interface.offered_skills {
        if skill.skill_key.trim().is_empty() || !offered.insert(skill.skill_key.as_str()) {
            return Err(TeamServiceError::Denied);
        }
    }
    if requested.iter().all(|key| offered.contains(key.as_str())) {
        Ok(())
    } else {
        Err(TeamServiceError::Denied)
    }
}

#[cfg(test)]
mod tests;
