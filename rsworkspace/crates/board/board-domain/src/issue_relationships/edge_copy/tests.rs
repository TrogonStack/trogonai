use super::*;
use crate::issue_relationships::v1;
use trogon_decider::Evolve;

fn depends(from: &str, to: &str) -> RelationshipEvent {
    RelationshipEvent {
        event: Some(
            v1::DependencyAdded {
                blocked_issue_id: from.into(),
                blocker_issue_id: to.into(),
            }
            .into(),
        ),
    }
}

#[test]
fn destination_dependency_path_quarantines_only_the_edge_that_closes_it() {
    let existing = IssueGraph::default().evolve(&depends("A", "B")).unwrap();
    for inputs in [
        vec![depends("X", "A"), depends("B", "X")],
        vec![depends("B", "X"), depends("X", "A")],
    ] {
        let result = copy_edges(&existing, &inputs).unwrap();
        assert_eq!(result.applied, [depends("B", "X")]);
        assert_eq!(result.quarantined.len(), 1);
        let refused = &result.quarantined[0];
        assert_eq!(refused.edge, EdgeKey::from_event(&depends("X", "A")));
        assert_eq!(refused.conflicting_path, ["A", "B", "X"]);
        let graph = existing.clone().evolve(&result.applied[0]).unwrap();
        assert!(graph.relationships("X").blocked_by.is_empty());
        assert_eq!(graph.relationships("B").blocked_by, ["X"]);
        assert_eq!(graph.relationships("A").blocked_by, ["B"]);
    }
}

#[test]
fn reordering_uses_copied_children_and_ignores_quarantined_edges() {
    let child = |id: &str| RelationshipEvent {
        event: Some(
            v1::ChildPlaced {
                child_issue_id: id.into(),
                parent_issue_id: "parent".into(),
                ..Default::default()
            }
            .into(),
        ),
    };
    let graph = IssueGraph::default();
    let mut copy = copy_edges(&graph, &[child("a"), child("c"), child("parent"), child("b")]).unwrap();
    let desired = ["c".into(), "parent".into(), "a".into(), "b".into()];
    copy.reorder(ChildOrder {
        parent: "parent",
        desired: &desired,
        baseline: None,
    })
    .unwrap();
    assert_eq!(copy.quarantined.len(), 1);
    let replayed = copy.applied.iter().try_fold(graph, Evolve::evolve).unwrap();
    assert_eq!(replayed.relationships("parent").children, ["c", "a", "b"]);
}

#[test]
fn returning_an_unchanged_child_order_preserves_destination_edits() {
    let mut graph = IssueGraph::default();
    for child in ["b", "a", "local"] {
        graph = graph
            .evolve(&RelationshipEvent {
                event: Some(
                    v1::ChildPlaced {
                        child_issue_id: child.into(),
                        parent_issue_id: "parent".into(),
                        ..Default::default()
                    }
                    .into(),
                ),
            })
            .unwrap();
    }
    let mut copy = copy_edges(&graph, &[]).unwrap();
    let desired = ["a".into(), "b".into()];
    copy.reorder(ChildOrder {
        parent: "parent",
        desired: &desired,
        baseline: Some(&desired),
    })
    .unwrap();
    assert!(copy.applied.is_empty());
}
