use anyhow::Result;
use board_domain::issue_relationships::{IssueGraph, RelationshipEventCase as Case, v1};

use super::*;

fn placed(child: &str, parent: &str) -> RelationshipEvent {
    relationship_event(Case::ChildPlaced(Box::new(v1::ChildPlaced {
        child: child.into(),
        parent: parent.into(),
        before: None,
        previous_parent: None,
    })))
}

fn converge(graph: &mut IssueGraph, issue: &str, edges: &TransferEdges) -> Result<()> {
    for _ in 0..16 {
        let Some(event) = next_reconcile_edge(graph, issue, edges, None)? else {
            return Ok(());
        };
        *graph = graph.clone().evolve(&event)?;
    }
    anyhow::bail!("relationship handoff did not converge")
}

#[test]
fn transfer_edges_keep_the_source_child_order() -> Result<()> {
    let graph = IssueGraph::default()
        .evolve(&placed("child-b", "parent"))?
        .evolve(&placed("child-a", "parent"))?
        .evolve(&relationship_event(Case::DependencyAdded(Box::new(
            v1::DependencyAdded {
                blocked: "parent".into(),
                blocker: "blocker".into(),
            },
        ))))?
        .evolve(&relationship_event(Case::DependencyAdded(Box::new(
            v1::DependencyAdded {
                blocked: "blocked".into(),
                blocker: "parent".into(),
            },
        ))))?
        .evolve(&relationship_event(Case::RelatedAdded(Box::new(v1::RelatedAdded {
            issue: "parent".into(),
            other: "peer".into(),
        }))))?;

    let edges = TransferEdges::from_graph(&graph, "parent", "elsewhere/parent");

    assert_eq!(edges.children, ["child-b", "child-a"]);
    assert_eq!(edges.blocked_by, BTreeSet::from(["blocker".into()]));
    assert_eq!(edges.blocks, BTreeSet::from(["blocked".into()]));
    assert_eq!(edges.related, BTreeSet::from(["peer".into()]));
    Ok(())
}

#[test]
fn missing_children_are_appended_in_source_order() -> Result<()> {
    let mut graph = IssueGraph::default();
    let edges = TransferEdges {
        children: vec!["child-a".into(), "child-b".into(), "child-c".into()],
        ..Default::default()
    };

    converge(&mut graph, "parent", &edges)?;

    assert_eq!(
        graph.relationships("parent").children,
        ["child-a", "child-b", "child-c"]
    );
    assert!(next_reconcile_edge(&graph, "parent", &edges, None)?.is_none());
    Ok(())
}

#[test]
fn existing_children_are_reordered_without_duplicate_edges() -> Result<()> {
    let mut graph = IssueGraph::default()
        .evolve(&placed("child-c", "parent"))?
        .evolve(&placed("child-a", "parent"))?
        .evolve(&placed("child-b", "parent"))?;
    let edges = TransferEdges {
        children: vec!["child-a".into(), "child-b".into(), "child-c".into()],
        ..Default::default()
    };

    converge(&mut graph, "parent", &edges)?;

    assert_eq!(
        graph.relationships("parent").children,
        ["child-a", "child-b", "child-c"]
    );
    assert!(next_reconcile_edge(&graph, "parent", &edges, None)?.is_none());
    Ok(())
}

#[test]
fn a_return_keeps_destination_order_when_the_source_order_is_unchanged() -> Result<()> {
    let baseline = TransferEdges {
        children: vec!["child-a".into(), "child-b".into(), "child-c".into()],
        ..Default::default()
    };
    let edges = TransferEdges {
        children: baseline.children.clone(),
        ..Default::default()
    };
    let mut graph = IssueGraph::default()
        .evolve(&placed("child-c", "parent"))?
        .evolve(&placed("child-a", "parent"))?
        .evolve(&placed("child-b", "parent"))?;

    for _ in 0..16 {
        let Some(event) = next_reconcile_edge(&graph, "parent", &edges, Some(&baseline))? else {
            break;
        };
        graph = graph.evolve(&event)?;
    }

    assert_eq!(
        graph.relationships("parent").children,
        ["child-c", "child-a", "child-b"]
    );
    Ok(())
}
