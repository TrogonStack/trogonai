use super::*;

fn attach(child: &str, parent: &str) -> RelationshipEvent {
    RelationshipEvent::ChildPlaced {
        child: child.into(),
        parent: parent.into(),
        before: None,
        previous_parent: None,
    }
}

#[test]
fn moving_a_subtree_checks_descendants_and_preserves_order_when_rejected() {
    let mut graph = IssueGraph::default();
    for n in 0..MAX_SUB_LEVELS {
        graph = graph.evolve(&attach(&(n + 1).to_string(), &n.to_string())).unwrap();
    }
    graph = graph.evolve(&attach("child", "other")).unwrap();
    assert_eq!(
        graph.validate(&attach("other", "7")),
        Err(RelationshipError::HierarchyDepth)
    );
    assert_eq!(graph.validate(&attach("0", "8")), Err(RelationshipError::Cycle));
    assert!(graph.validate(&attach("other", "6")).is_ok());
    assert_eq!(graph.relationships("other").children, ["child"]);
}

#[test]
fn full_parent_can_reorder_but_not_insert_an_extra_child() {
    let mut graph = IssueGraph::default();
    for n in 0..MAX_CHILDREN {
        graph = graph.evolve(&attach(&n.to_string(), "parent")).unwrap();
    }
    assert_eq!(
        graph.validate(&attach("extra", "parent")),
        Err(RelationshipError::ChildLimit)
    );
    let place = RelationshipEvent::ChildPlaced {
        child: "99".into(),
        parent: "parent".into(),
        before: Some("0".into()),
        previous_parent: Some("parent".into()),
    };
    graph = graph.evolve(&place).unwrap();
    assert_eq!(&graph.relationships("parent").children[..2], ["99", "0"]);
}
