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
