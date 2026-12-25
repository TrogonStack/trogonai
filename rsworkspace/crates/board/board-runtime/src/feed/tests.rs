use board_domain::issue_relationships::{RelationshipEventCase, v1};
use serde_json::{Value, json};

use super::*;

fn relationship(event: RelationshipEventCase) -> RelationshipEvent {
    RelationshipEvent { event: Some(event) }
}

fn child_placed() -> RelationshipEvent {
    relationship(RelationshipEventCase::ChildPlaced(Box::new(v1::ChildPlaced {
        child_issue_id: "iss_child".into(),
        parent_issue_id: "iss_parent".into(),
        before_issue_id: Some("iss_sibling".into()),
        previous_parent_issue_id: Some("iss_previous".into()),
    })))
}

fn encoded_change(change: RelationshipEvent) -> Value {
    let payload = FeedPayload::IssueRelationship {
        thread: "thr_parent".into(),
        channel: "dev".parse().unwrap(),
        change: change.clone(),
    };
    let mut encoded = serde_json::to_value(&payload).unwrap();
    assert_eq!(encoded["aggregate"], "issue_relationship");
    assert_eq!(encoded["event"]["thread"], "thr_parent");
    let FeedPayload::IssueRelationship { change: decoded, .. } = serde_json::from_value(encoded.clone()).unwrap()
    else {
        panic!("expected a relationship payload");
    };
    assert_eq!(decoded, change);
    encoded["event"]["change"].take()
}

#[test]
fn relationship_events_are_protobuf_json() {
    assert_eq!(
        encoded_change(child_placed()),
        json!({"childPlaced": {
            "childIssueId": "iss_child",
            "parentIssueId": "iss_parent",
            "beforeIssueId": "iss_sibling",
            "previousParentIssueId": "iss_previous",
        }})
    );
}

#[test]
fn relationships_nested_in_a_transfer_decision_are_protobuf_json() {
    let decision = relationship(RelationshipEventCase::TransferDecided(Box::new(
        v1::TransferRelationshipDecision {
            transfer_id: "transfer".into(),
            step: "copy".into(),
            input_digest: b"digest".to_vec(),
            applied: vec![child_placed()],
            quarantined: Vec::new(),
        },
    )));
    assert_eq!(
        encoded_change(decision),
        json!({"transferDecided": {
            "transferId": "transfer",
            "step": "copy",
            "inputDigest": "ZGlnZXN0",
            "applied": [{"childPlaced": {
                "childIssueId": "iss_child",
                "parentIssueId": "iss_parent",
                "beforeIssueId": "iss_sibling",
                "previousParentIssueId": "iss_previous",
            }}],
        }})
    );
}

#[test]
fn issue_references_in_feed_payloads_are_named_after_issues() {
    let artifact = FeedPayload::Artifact {
        issue_id: "iss_1".into(),
        channel: "dev".parse().unwrap(),
        number: 4,
        revision: 1,
        kind: "artifact.created".into(),
    };
    assert_eq!(
        serde_json::to_value(artifact).unwrap(),
        json!({"aggregate": "artifact", "event": {
            "issue_id": "iss_1", "channel": "dev", "number": 4, "revision": 1, "kind": "artifact.created",
        }})
    );
    let duplicate = FeedPayload::DuplicateRelationship {
        thread: "thr_1".into(),
        channel: "dev".parse().unwrap(),
        source_issue_id: "iss_2".into(),
        canonical_issue_id: "iss_1".into(),
        kind: "issue.duplicate_marked".into(),
    };
    assert_eq!(
        serde_json::to_value(duplicate).unwrap(),
        json!({"aggregate": "duplicate_relationship", "event": {
            "thread": "thr_1", "channel": "dev", "source_issue_id": "iss_2", "canonical_issue_id": "iss_1",
            "kind": "issue.duplicate_marked",
        }})
    );
}
