use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{
    EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode,
    SnapshotPayloadEncode, SnapshotType, StreamPosition,
};

use super::*;

fn decode(event_type: &str, payload: &[u8]) -> v1::RelationshipEvent {
    <v1::RelationshipEvent as EventDecode>::decode(EventData::new(event_type, payload))
        .unwrap()
        .into_decoded()
        .unwrap()
}

fn event_type_of(case: &RelationshipEventCase) -> &'static str {
    match case {
        RelationshipEventCase::TransferDecided(_) => {
            <v1::TransferRelationshipDecision as buffa::MessageName>::FULL_NAME
        }
        RelationshipEventCase::Relocated(_) => <v1::Relocated as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::RelatedAdded(_) => <v1::RelatedAdded as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::RelatedRemoved(_) => <v1::RelatedRemoved as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::ChildPlaced(_) => <v1::ChildPlaced as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::ChildRemoved(_) => <v1::ChildRemoved as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::DependencyAdded(_) => <v1::DependencyAdded as buffa::MessageName>::FULL_NAME,
        RelationshipEventCase::DependencyRemoved(_) => <v1::DependencyRemoved as buffa::MessageName>::FULL_NAME,
    }
}

fn assert_case(case: RelationshipEventCase, public_kind: &str) {
    let event = v1::RelationshipEvent {
        event: Some(case.clone()),
    };

    assert_eq!(event.kind(), public_kind);
    assert_eq!(event.event_type().unwrap(), event_type_of(&case));

    let encoded = EventEncode::encode(&event).unwrap();
    let decoded = decode(event.event_type().unwrap(), &encoded);

    assert_eq!(decoded.event, Some(case));
}

#[test]
fn every_relationship_event_case_round_trips_with_its_public_kind() {
    assert_case(
        v1::TransferRelationshipDecision::default().into(),
        "issue.transfer_relationship_decided",
    );
    assert_case(
        v1::Relocated {
            previous: "board/issue-1".into(),
            current: "board/issue-2".into(),
        }
        .into(),
        "issue.relocated",
    );
    assert_case(
        v1::RelatedAdded {
            issue: "board/issue-1".into(),
            other: "board/issue-2".into(),
        }
        .into(),
        "issue.related_added",
    );
    assert_case(
        v1::RelatedRemoved {
            issue: "board/issue-1".into(),
            other: "board/issue-2".into(),
        }
        .into(),
        "issue.related_removed",
    );
    assert_case(
        v1::ChildPlaced {
            child: "board/child".into(),
            parent: "board/parent".into(),
            before: Some("board/sibling".into()),
            previous_parent: Some("board/old-parent".into()),
        }
        .into(),
        "issue.child_placed",
    );
    assert_case(
        v1::ChildRemoved {
            child: "board/child".into(),
            parent: "board/parent".into(),
        }
        .into(),
        "issue.child_removed",
    );
    assert_case(
        v1::DependencyAdded {
            blocked: "board/blocked".into(),
            blocker: "board/blocker".into(),
        }
        .into(),
        "issue.dependency_added",
    );
    assert_case(
        v1::DependencyRemoved {
            blocked: "board/blocked".into(),
            blocker: "board/blocker".into(),
        }
        .into(),
        "issue.dependency_removed",
    );
}

#[test]
fn event_codec_rejects_missing_case() {
    let event = v1::RelationshipEvent::default();

    assert!(matches!(
        EventEncode::encode(&event),
        Err(RelationshipEventPayloadError::MissingEvent)
    ));
    assert!(matches!(
        event.event_type(),
        Err(RelationshipEventPayloadError::MissingEvent)
    ));
}

#[test]
fn event_decode_skips_unknown_type() {
    assert!(matches!(
        <v1::RelationshipEvent as EventDecode>::decode(EventData::new("trogonai.board.relationships.v1.Unknown", &[])),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn event_decode_rejects_malformed_payload() {
    assert!(matches!(
        <v1::RelationshipEvent as EventDecode>::decode(EventData::new(
            <v1::Relocated as buffa::MessageName>::FULL_NAME,
            b"\0"
        )),
        Err(RelationshipEventPayloadError::Decode(_))
    ));
}

#[test]
fn event_decode_does_not_read_legacy_json_kind_names() {
    let legacy = serde_json::to_vec(&serde_json::json!({
        "previous": "board/issue-1",
        "current": "board/issue-2"
    }))
    .unwrap();

    assert!(matches!(
        <v1::RelationshipEvent as EventDecode>::decode(EventData::new("issue.relocated", &legacy)),
        Ok(EventDecodeOutcome::Skipped)
    ));
}

#[test]
fn child_placement_exposes_all_affected_endpoints() {
    let event = v1::RelationshipEvent {
        event: Some(
            v1::ChildPlaced {
                child: "board/child".into(),
                parent: "board/parent".into(),
                before: Some("board/sibling".into()),
                previous_parent: Some("board/old-parent".into()),
            }
            .into(),
        ),
    };

    assert_eq!(event.endpoints(), ("board/child", "board/parent"));
    assert_eq!(
        event.affected(),
        ["board/child", "board/parent", "board/old-parent", "board/sibling"]
    );
}

fn full_state() -> state_v1::IssueGraphSnapshot {
    state_v1::IssueGraphSnapshot {
        transfers: Vec::new(),
        parents: vec![state_v1::ParentEntry {
            child: "board/child".into(),
            parent: "board/parent".into(),
        }],
        children: vec![state_v1::ChildrenEntry {
            parent: "board/parent".into(),
            children: vec!["board/child".into(), "board/sibling".into()],
        }],
        blockers: vec![state_v1::BlockerEntry {
            blocked: "board/blocked".into(),
            blockers: vec!["board/blocker-a".into(), "board/blocker-b".into()],
        }],
        related: vec![state_v1::RelatedEntry {
            issue: "board/issue-1".into(),
            other: "board/issue-2".into(),
        }],
    }
}

#[test]
fn state_snapshot_round_trips_all_graph_entries() {
    let state = full_state();

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded =
        <state_v1::IssueGraphSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}

#[test]
fn state_snapshot_type_uses_generated_full_name() {
    assert_eq!(
        <state_v1::IssueGraphSnapshot as SnapshotType>::snapshot_type()
            .unwrap()
            .as_str(),
        <state_v1::IssueGraphSnapshot as buffa::MessageName>::FULL_NAME
    );
}

#[test]
fn state_snapshot_decode_rejects_malformed_payload() {
    assert!(<state_v1::IssueGraphSnapshot as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(b"\0")).is_err());
}

#[test]
fn state_snapshot_rejects_type_mismatch() {
    let state = full_state();
    let encoded = EncodedSnapshot::new(
        "trogonai.board.relationships.state.v1.WrongSnapshot",
        StreamPosition::try_new(7).unwrap(),
        state.encode_to_vec(),
    );

    assert!(matches!(
        decode_snapshot::<state_v1::IssueGraphSnapshot>(encoded),
        Err(trogon_decider_runtime::snapshot::SnapshotDecodeError::UnexpectedType { .. })
    ));
}
