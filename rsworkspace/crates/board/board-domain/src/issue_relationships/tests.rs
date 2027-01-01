use super::*;
use trogon_decider_runtime::{
    EventData, EventDecode, EventEncode, EventType, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
};

fn event(case: RelationshipEventCase) -> RelationshipEvent {
    RelationshipEvent { event: Some(case) }
}

fn check(graph: &IssueGraph, event: &RelationshipEvent) -> Result<(), RelationshipError> {
    GraphIndex::from(graph).validate(event.event.as_ref().unwrap())
}

#[test]
fn invalid_relationships_are_rejected_at_construction_and_replay() {
    for (event, expected) in [
        (RelationshipEvent::default(), RelationshipError::InvalidEvent),
        (attach("same", "same"), RelationshipError::Cycle),
        (
            event(v1::TransferRelationshipDecision::default().into()),
            RelationshipError::InvalidEvent,
        ),
    ] {
        assert!(matches!(RelationshipCommand::try_from(event), Err(error) if error == expected));
    }
    assert!(matches!(
        IssueGraph::default().evolve(&attach("same", "same")),
        Err(RelationshipError::Cycle)
    ));
}

fn attach(child: &str, parent: &str) -> RelationshipEvent {
    event(
        v1::ChildPlaced {
            child_issue_id: child.into(),
            parent_issue_id: parent.into(),
            before_issue_id: None,
            previous_parent_issue_id: None,
        }
        .into(),
    )
}

#[test]
fn moving_a_subtree_checks_descendants_and_preserves_order_when_rejected() {
    let mut graph = IssueGraph::default();
    for n in 0..MAX_SUB_LEVELS {
        graph = graph.evolve(&attach(&(n + 1).to_string(), &n.to_string())).unwrap();
    }
    graph = graph.evolve(&attach("child", "other")).unwrap();
    assert!(graph.has_consistent_hierarchy());
    assert_eq!(
        check(&graph, &attach("other", "7")),
        Err(RelationshipError::HierarchyDepth)
    );
    assert_eq!(check(&graph, &attach("0", "8")), Err(RelationshipError::Cycle));
    assert!(check(&graph, &attach("other", "6")).is_ok());
    assert_eq!(graph.relationships("other").children, ["child"]);
}

#[test]
fn full_parent_can_reorder_but_not_insert_an_extra_child() {
    let mut graph = IssueGraph::default();
    for n in 0..MAX_CHILDREN {
        graph = graph.evolve(&attach(&n.to_string(), "parent")).unwrap();
    }
    assert!(graph.has_consistent_hierarchy());
    assert_eq!(
        check(&graph, &attach("extra", "parent")),
        Err(RelationshipError::ChildLimit)
    );
    let place = event(
        v1::ChildPlaced {
            child_issue_id: "99".into(),
            parent_issue_id: "parent".into(),
            before_issue_id: Some("0".into()),
            previous_parent_issue_id: Some("parent".into()),
        }
        .into(),
    );
    graph = graph.evolve(&place).unwrap();
    assert_eq!(&graph.relationships("parent").children[..2], ["99", "0"]);
}

#[test]
fn related_and_dependency_edges_keep_sorted_order_and_validation() {
    let related = event(
        v1::RelatedAdded {
            issue_id: "b".into(),
            other_issue_id: "a".into(),
        }
        .into(),
    );
    let graph = IssueGraph::default().evolve(&related).unwrap();
    assert_eq!(graph.relationships("a").related, ["b"]);
    assert_eq!(graph.relationships("b").related, ["a"]);
    assert_eq!(check(&graph, &related), Err(RelationshipError::AlreadyExists));

    let dependency = event(
        v1::DependencyAdded {
            blocked_issue_id: "b".into(),
            blocker_issue_id: "a".into(),
        }
        .into(),
    );
    let graph = graph.evolve(&dependency).unwrap();
    assert_eq!(graph.relationships("b").blocked_by, ["a"]);
    assert_eq!(graph.relationships("a").blocks, ["b"]);

    let cycle = event(
        v1::DependencyAdded {
            blocked_issue_id: "a".into(),
            blocker_issue_id: "b".into(),
        }
        .into(),
    );
    assert_eq!(check(&graph, &cycle), Err(RelationshipError::Cycle));
}

#[test]
fn relocation_rewrites_every_graph_edge() {
    let graph = IssueGraph::default()
        .evolve(&attach("child", "old"))
        .unwrap()
        .evolve(&event(
            v1::RelatedAdded {
                issue_id: "old".into(),
                other_issue_id: "peer".into(),
            }
            .into(),
        ))
        .unwrap()
        .evolve(&event(
            v1::DependencyAdded {
                blocked_issue_id: "old".into(),
                blocker_issue_id: "blocker".into(),
            }
            .into(),
        ))
        .unwrap();

    let graph = graph
        .evolve(&event(
            v1::Relocated {
                previous_issue_id: "old".into(),
                current_issue_id: "new".into(),
            }
            .into(),
        ))
        .unwrap();

    assert_eq!(graph.relationships("new").children, ["child"]);
    assert_eq!(graph.relationships("child").parent.as_deref(), Some("new"));
    assert_eq!(graph.relationships("new").related, ["peer"]);
    assert_eq!(graph.relationships("new").blocked_by, ["blocker"]);
    assert!(graph.relationships("old").children.is_empty());
}

#[test]
fn graph_snapshot_payload_round_trips_through_protobuf() {
    let graph = IssueGraph::default()
        .evolve(&attach("child", "parent"))
        .unwrap()
        .evolve(&event(
            v1::RelatedAdded {
                issue_id: "parent".into(),
                other_issue_id: "peer".into(),
            }
            .into(),
        ))
        .unwrap();

    let encoded = SnapshotPayloadEncode::encode(&graph).unwrap();
    let decoded = <IssueGraph as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, graph);
    assert_eq!(
        <IssueGraph as SnapshotType>::snapshot_type().unwrap().as_str(),
        "trogonai.board.relationships.state.v1.IssueGraphSnapshot"
    );
}

#[test]
fn protobuf_event_codec_round_trips_canonical_type_names() {
    let event = attach("child", "parent");
    let encoded = EventEncode::encode(&event).unwrap();
    let decoded =
        <RelationshipEvent as EventDecode>::decode(EventData::new(event.event_type().unwrap(), &encoded)).unwrap();

    assert_eq!(decoded, Some(event));
}

#[test]
fn missing_protobuf_event_is_rejected() {
    let event = RelationshipEvent::default();
    assert_eq!(
        IssueGraph::default().evolve(&event),
        Err(RelationshipError::InvalidEvent)
    );
}

#[test]
fn an_inconsistent_hierarchy_cannot_be_restored_for_a_command() {
    let mut state =
        state_v1::IssueGraphSnapshot::from(IssueGraph::default().evolve(&attach("child", "parent")).unwrap());
    state.children.clear();
    let bytes = SnapshotPayloadEncode::encode(&state).unwrap();
    assert!(matches!(
        IssueGraph::decode(SnapshotPayloadData::new(&bytes)),
        Err(IssueGraphSnapshotDecodeError::Hierarchy(_))
    ));
    assert!(serde_json::from_value::<IssueGraph>(serde_json::to_value(&state).unwrap()).is_err());
    assert_eq!(IssueGraph::try_from(state), Err(InconsistentHierarchyError));
}
