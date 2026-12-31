use buffa::Message;
use trogon_session_plan::wire::agent;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{AgentConfigurationRef, AgentRevisionRef, Digest};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;

#[test]
fn ready_egress_binds_the_grant_to_the_owned_project_and_exact_agent_configuration() {
    let revision = AgentRevisionRef {
        agent_id: "agent".into(),
        revision_number: 2,
        configuration: AgentConfigurationRef {
            configuration_digest: Digest {
                algorithm: "sha256".into(),
                value: vec![9; 32],
            }
            .into(),
        }
        .into(),
    };
    let mut query = SessionEgressQuery {
        tenant_id: NodeId { value: "tenant".into() },
        project: ProjectResourceParent {
            project_id: ProjectId {
                value: "project".into(),
            }
            .into(),
        },
        session_id: SessionId {
            value: "session".into(),
        },
        execution_attempt_id: "attempt".into(),
        agent_revision: revision.clone(),
        plan_digest: Default::default(),
        destination: Default::default(),
    };
    let plan = ReadyPlanIdentity {
        project_id: trogonai_proto::session_contracts::trogonai::projects::projects::v1alpha1::ProjectId {
            value: "project".into(),
        },
        agent_revision: agent::AgentRevisionRef::decode_from_slice(&revision.encode_to_vec()).unwrap(),
    };
    assert_eq!(verify_identity(&query, &plan), Ok(()));

    query.project.project_id = ProjectId {
        value: "another-project".into(),
    }
    .into();
    assert!(matches!(
        verify_identity(&query, &plan),
        Err(AdmissionError::Denied("egress plan project"))
    ));
    query.project.project_id = ProjectId {
        value: "project".into(),
    }
    .into();

    query.agent_revision.revision_number += 1;
    assert!(matches!(
        verify_identity(&query, &plan),
        Err(AdmissionError::Denied("egress plan Agent revision"))
    ));
    query.agent_revision.revision_number = revision.revision_number;

    query.agent_revision.configuration = AgentConfigurationRef {
        configuration_digest: Digest {
            algorithm: "sha256".into(),
            value: vec![8; 32],
        }
        .into(),
    }
    .into();
    assert!(matches!(
        verify_identity(&query, &plan),
        Err(AdmissionError::Denied("egress plan Agent revision"))
    ));
}
