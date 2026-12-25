use super::*;
use crate::issue_relationships::v1;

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
        let result = copy_edges(&existing, inputs).unwrap();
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
