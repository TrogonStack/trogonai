use buffa::{Message, MessageField, MessageName};
use trogon_decider::{EventData, EventDecode, EventEncode, EventType};
#[cfg(feature = "teams-runtime")]
use trogon_decider_runtime::{SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType};

#[cfg(feature = "teams-runtime")]
use super::TeamStateSnapshot;
use super::{
    AgentId, AnswerSessionInputRequest, Event, GetSessionInputRequest, MemberAdded, MemberRemoved, ProjectId,
    RequestSessionInputRequest, SessionInput, TeamCreated, TeamEvent, TeamEventPayloadError, TeamId, TeamScope,
    TenantId,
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

#[test]
fn session_input_wire_roundtrips_without_content_or_actor_fields() {
    let pending = SessionInput {
        request_id: Some("input_req_1".into()),
        handoff_id: Some("handoff_review_1".into()),
        revision: Some(1),
        expires_at_ms: Some(1_735_689_600_000),
        state: Some("pending".into()),
        choice: None,
    };
    let bytes = pending.encode_to_vec();
    assert_eq!(SessionInput::decode_from_slice(&bytes).unwrap(), pending);

    let answered = SessionInput {
        request_id: Some("input_req_1".into()),
        handoff_id: Some("handoff_review_1".into()),
        revision: Some(2),
        expires_at_ms: Some(1_735_689_600_000),
        state: Some("answered".into()),
        choice: Some("correctness".into()),
    };
    let bytes = answered.encode_to_vec();
    assert_eq!(SessionInput::decode_from_slice(&bytes).unwrap(), answered);

    let request = RequestSessionInputRequest {
        handoff_id: Some("handoff_review_1".into()),
        peer_id: Some("peer-1".into()),
        connector_id: Some("connector-1".into()),
        generation: Some(7),
    };
    assert_eq!(
        RequestSessionInputRequest::decode_from_slice(&request.encode_to_vec()).unwrap(),
        request
    );

    let get = GetSessionInputRequest {
        project_id: MessageField::some(ProjectId {
            value: "project-1".into(),
        }),
        team_id: MessageField::some(TeamId {
            value: Some("team-1".into()),
        }),
        handoff_id: Some("handoff_review_1".into()),
        peer_id: None,
        connector_id: None,
        generation: None,
    };
    assert_eq!(
        GetSessionInputRequest::decode_from_slice(&get.encode_to_vec()).unwrap(),
        get
    );

    let answer = AnswerSessionInputRequest {
        project_id: MessageField::some(ProjectId {
            value: "project-1".into(),
        }),
        team_id: MessageField::some(TeamId {
            value: Some("team-1".into()),
        }),
        handoff_id: Some("handoff_review_1".into()),
        request_id: Some("input_req_1".into()),
        expected_revision: Some(1),
        decision: Some("decline".into()),
    };
    assert_eq!(
        AnswerSessionInputRequest::decode_from_slice(&answer.encode_to_vec()).unwrap(),
        answer
    );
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
