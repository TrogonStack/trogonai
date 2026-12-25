use anyhow::Result;
use board_domain::issue_relationships::RelationshipCommand;
use board_domain::issue_relationships::{IssueGraph, RelationshipEventCase as Case, v1};
use tokio::sync::Barrier;

use super::*;

fn placed(child: &str, parent: &str) -> RelationshipEvent {
    relationship_event(Case::ChildPlaced(Box::new(v1::ChildPlaced {
        child_issue_id: child.into(),
        parent_issue_id: parent.into(),
        before_issue_id: None,
        previous_parent_issue_id: None,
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
                blocked_issue_id: "parent".into(),
                blocker_issue_id: "blocker".into(),
            },
        ))))?
        .evolve(&relationship_event(Case::DependencyAdded(Box::new(
            v1::DependencyAdded {
                blocked_issue_id: "blocked".into(),
                blocker_issue_id: "parent".into(),
            },
        ))))?
        .evolve(&relationship_event(Case::RelatedAdded(Box::new(v1::RelatedAdded {
            issue_id: "parent".into(),
            other_issue_id: "peer".into(),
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

#[tokio::test]
async fn a_concurrent_relocation_replays_the_quarantined_edge_after_restart() -> Result<()> {
    let server = crate::test_support::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let board = "brd_01jd0000000000000000000050";
    let depends = |from: &str, to: &str| {
        relationship_event(RelationshipEventCase::DependencyAdded(Box::new(
            relationship_v1::DependencyAdded {
                blocked_issue_id: format!("{board}/{from}"),
                blocker_issue_id: format!("{board}/{to}"),
            },
        )))
    };
    let graph = store.relationship_feed(board);
    let existing = RelationshipCommand {
        event: depends("A", "B"),
    };
    graph.command(&existing).execute().await?;
    let input = TransferGraphCommand {
        transfer_id: "transfer".into(),
        step: "copy".into(),
        input_digest: vec![7; 32],
        changes: vec![depends("X", "A"), depends("B", "X")],
    };
    let barrier = Barrier::new(2);
    let attempt = || async {
        barrier.wait().await;
        execute_graph_step(&store, board, "owner", &input).await
    };
    let (left, right) = tokio::join!(attempt(), attempt());
    let result = left?;
    assert_eq!(result, right?);
    assert_eq!(result.applied, [depends("B", "X")]);
    assert_eq!(result.quarantined.len(), 1);
    let skipped = &result.quarantined[0];
    assert_eq!(skipped.from_issue_id, format!("{board}/X"));
    assert_eq!(skipped.to_issue_id, format!("{board}/A"));
    assert_eq!(
        skipped.conflicting_path_issue_ids,
        ["A", "B", "X"].map(|id| format!("{board}/{id}"))
    );
    let subject = format!("trogonai.board.v1.events.{board}.issue_relationships.relationships");
    let position = store.stream().get_last_raw_message_by_subject(&subject).await?.sequence;
    drop(store);
    let opened = Store::open(server.jetstream().await).await?;
    assert_eq!(result, execute_graph_step(&opened, board, "owner", &input).await?);
    assert_eq!(
        position,
        opened
            .stream()
            .get_last_raw_message_by_subject(&subject)
            .await?
            .sequence
    );
    Ok(())
}
