use buffa::{Message, MessageField, MessageName};
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventType};
#[cfg(feature = "teams-runtime")]
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};

#[cfg(feature = "teams-runtime")]
use super::TeamStateSnapshot;
use super::{
    AgentId, Event, MemberAdded, MemberRemoved, ProjectId, TeamCreated, TeamEvent, TeamEventPayloadError, TeamId,
    TeamScope, TenantId,
};

fn scope() -> TeamScope {
    TeamScope {
        tenant_id: MessageField::some(TenantId { value: "tenant".into() }),
        project_id: MessageField::some(ProjectId {
            value: "project".into(),
        }),
        team_id: MessageField::some(TeamId {
            value: Some("checkout".into()),
        }),
    }
}

fn roundtrip(payload: impl Message + MessageName + Into<Event>) {
    let bytes = payload.encode_to_vec();
    let event = TeamEvent {
        event: Some(payload.into()),
    };
    assert_eq!(EventEncode::encode(&event).unwrap(), bytes);
    let data = EventData::new(event.event_type().unwrap(), &bytes);
    assert_eq!(
        <TeamEvent as EventDecode>::decode(data).unwrap().into_decoded(),
        Some(event)
    );
}

#[test]
fn concrete_events_retain_the_scope_revision_and_member() {
    roundtrip(TeamCreated {
        scope: MessageField::some(scope()),
        revision: Some(1),
    });
    let agent_id = MessageField::some(AgentId { value: "agent".into() });
    roundtrip(MemberAdded {
        scope: MessageField::some(scope()),
        revision: Some(2),
        agent_id: agent_id.clone(),
    });
    roundtrip(MemberRemoved {
        scope: MessageField::some(scope()),
        revision: Some(3),
        agent_id,
    });
}

#[test]
fn an_unrecognized_membership_change_must_not_disappear_during_replay() {
    let event = TeamEvent::default();
    assert!(matches!(event.event_type(), Err(TeamEventPayloadError::MissingEvent)));
    assert!(matches!(
        EventEncode::encode(&event),
        Err(TeamEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        <TeamEvent as EventDecode>::decode(EventData::new("future.MembershipChanged", &[])),
        Err(TeamEventPayloadError::UnknownEventType { .. })
    ));
    assert!(matches!(
        <TeamEvent as EventDecode>::decode(EventData::new(MemberRemoved::FULL_NAME, &[0xff])),
        Err(TeamEventPayloadError::Decode(_))
    ));
}

#[cfg(feature = "teams-runtime")]
#[test]
fn snapshot_preserves_the_scoped_membership_and_revision() {
    let state = TeamStateSnapshot {
        scope: MessageField::some(scope()),
        revision: Some(2),
        member_ids: vec![AgentId { value: "agent".into() }],
    };
    assert_eq!(
        TeamStateSnapshot::snapshot_type().unwrap().as_str(),
        "trogonai.teams.state.v1alpha1.TeamStateSnapshot"
    );
    let bytes = SnapshotPayloadEncode::encode(&state).unwrap();
    assert_eq!(
        <TeamStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&bytes)).unwrap(),
        state
    );
    assert!(<TeamStateSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&[0xff])).is_err());
}
