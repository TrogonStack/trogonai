use super::*;
use serde_json::json;

fn event(event: RelationshipEventCase) -> RelationshipEvent {
    RelationshipEvent { event: Some(event) }
}

fn encode(event: &RelationshipEvent) -> serde_json::Value {
    let mut bytes = Vec::new();
    let mut serializer = serde_json::Serializer::new(&mut bytes);
    serialize(event, &mut serializer).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn decode(value: serde_json::Value) -> RelationshipEvent {
    let json = value.to_string();
    let mut deserializer = serde_json::Deserializer::from_str(&json);
    deserialize(&mut deserializer).unwrap()
}

#[test]
fn relationship_feed_json_keeps_the_pre_protobuf_shape() {
    let cases = [
        (
            event(RelationshipEventCase::Relocated(Box::new(v1::Relocated {
                previous: "a".into(),
                current: "b".into(),
            }))),
            json!({"Relocated": {"previous": "a", "current": "b"}}),
        ),
        (
            event(RelationshipEventCase::RelatedAdded(Box::new(v1::RelatedAdded {
                issue: "a".into(),
                other: "b".into(),
            }))),
            json!({"RelatedAdded": {"issue": "a", "other": "b"}}),
        ),
        (
            event(RelationshipEventCase::RelatedRemoved(Box::new(v1::RelatedRemoved {
                issue: "a".into(),
                other: "b".into(),
            }))),
            json!({"RelatedRemoved": {"issue": "a", "other": "b"}}),
        ),
        (
            event(RelationshipEventCase::ChildPlaced(Box::new(v1::ChildPlaced {
                child: "a".into(),
                parent_issue_id: "b".into(),
                before: Some("c".into()),
                previous_parent_issue_id: Some("d".into()),
            }))),
            json!({"ChildPlaced": {
                "child": "a",
                "parent": "b",
                "before": "c",
                "previous_parent": "d"
            }}),
        ),
        (
            event(RelationshipEventCase::ChildRemoved(Box::new(v1::ChildRemoved {
                child: "a".into(),
                parent_issue_id: "b".into(),
            }))),
            json!({"ChildRemoved": {"child": "a", "parent": "b"}}),
        ),
        (
            event(RelationshipEventCase::DependencyAdded(Box::new(v1::DependencyAdded {
                blocked: "a".into(),
                blocker: "b".into(),
            }))),
            json!({"DependencyAdded": {"blocked": "a", "blocker": "b"}}),
        ),
        (
            event(RelationshipEventCase::DependencyRemoved(Box::new(
                v1::DependencyRemoved {
                    blocked: "a".into(),
                    blocker: "b".into(),
                },
            ))),
            json!({"DependencyRemoved": {"blocked": "a", "blocker": "b"}}),
        ),
    ];

    for (event, expected) in cases {
        let encoded = encode(&event);
        assert_eq!(encoded, expected);
        let decoded = decode(encoded);
        assert_eq!(decoded, event);
    }
}
