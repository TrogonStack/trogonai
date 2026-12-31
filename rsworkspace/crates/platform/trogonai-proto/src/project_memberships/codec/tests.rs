use buffa::{Message, MessageName};
use trogon_decider_runtime::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType};

use crate::project_memberships::{
    ProjectMembershipEventCase, ProjectMembershipEventPayloadError, projects_v1alpha1, v1alpha1,
};

fn revoked() -> v1alpha1::ProjectMembershipEvent {
    v1alpha1::ProjectMembershipEvent {
        event: Some(ProjectMembershipEventCase::from(v1alpha1::ProjectRoleRevoked {
            project_id: projects_v1alpha1::ProjectId { value: "p1".into() }.into(),
            principal_id: v1alpha1::PrincipalId { value: "alice".into() }.into(),
        })),
    }
}

#[test]
fn an_event_round_trips_through_the_public_codec() {
    let event = revoked();
    let encoded = EventEncode::encode(&event).unwrap();
    assert_eq!(event.event_type().unwrap(), v1alpha1::ProjectRoleRevoked::FULL_NAME);
    let decoded = <v1alpha1::ProjectMembershipEvent as EventDecode>::decode(EventData::new(
        v1alpha1::ProjectRoleRevoked::FULL_NAME,
        &encoded,
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn an_event_type_of_another_stream_is_skipped() {
    let outcome =
        <v1alpha1::ProjectMembershipEvent as EventDecode>::decode(EventData::new("other.Event", &[])).unwrap();
    assert!(matches!(outcome, EventDecodeOutcome::Skipped));
}

#[test]
fn an_empty_envelope_does_not_encode() {
    let empty = v1alpha1::ProjectMembershipEvent::default();
    assert!(matches!(
        EventEncode::encode(&empty),
        Err(ProjectMembershipEventPayloadError::MissingEvent)
    ));
    let _ = revoked().encode_to_vec();
}
