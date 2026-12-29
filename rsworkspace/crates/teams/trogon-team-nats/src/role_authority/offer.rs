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
mod tests {
    use super::*;
    use trogon_session_plan::wire::agent::{AgentInterface, OfferedSkill};

    fn configuration(keys: &[&str]) -> Vec<u8> {
        AgentConfiguration {
            interface: AgentInterface {
                offered_skills: keys
                    .iter()
                    .map(|key| OfferedSkill {
                        skill_key: (*key).into(),
                        display_name: "Publish".into(),
                        description: "Verify the checkout".into(),
                        tags: vec!["ship".into()],
                        ..Default::default()
                    })
                    .collect(),
                default_input_media_types: vec!["text/plain".into()],
                default_output_media_types: vec!["text/plain".into()],
                interaction: trogon_session_plan::wire::agent::InteractionCapabilities::default().into(),
            }
            .into(),
            ..Default::default()
        }
        .encode_to_vec()
    }

    #[test]
    fn only_exact_unambiguous_skill_keys_limit_work_grants() {
        let bytes = configuration(&["verify"]);
        let requested = ["verify".into()];
        assert_eq!(require_skills(&bytes, &requested), Ok(()));
        for extra in ["Verify", "verify ", "Publish", "ship"] {
            assert_eq!(
                require_skills(&bytes, &["verify".into(), extra.into()]),
                Err(TeamServiceError::Denied)
            );
        }
        for invalid in [
            configuration(&["verify", "verify"]),
            configuration(&["verify", " "]),
            configuration(&[]),
        ] {
            assert_eq!(require_skills(&invalid, &requested), Err(TeamServiceError::Denied));
        }
        assert_eq!(require_skills(&[0xff], &requested), Err(TeamServiceError::Denied));
    }
}
