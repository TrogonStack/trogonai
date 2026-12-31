use super::*;
use trogon_decider::testing::TestCase;
use trogonai_board_coordination_proto::tasks::v1::{TaskNeedsAbandoned, TaskNeedsCommitted};

fn apply(state: &TaskGraph, event: impl Into<Event>) -> Result<TaskGraph, GraphError> {
    state.clone().evolve(&TaskGraphEvent {
        event: Some(event.into()),
    })
}

#[test]
fn pending_edges_prevent_cycles_until_abandoned() {
    let a = TaskRegistered {
        task: "a".into(),
        thread_position: 1,
        ..Default::default()
    };
    let b = TaskRegistered {
        task: "b".into(),
        thread_position: 2,
        ..Default::default()
    };
    let graph = apply(&TaskGraph::default(), a.clone()).unwrap();
    let ab = TaskNeedsProposed {
        task: "a".into(),
        proposal: "ab".into(),
        needs: vec!["b".into()],
        ..Default::default()
    };
    let ba = TaskNeedsProposed {
        task: "b".into(),
        proposal: "ba".into(),
        needs: vec!["a".into()],
        ..Default::default()
    };
    assert_eq!(apply(&graph, ab.clone()), Err(GraphError::NotIndexed(vec!["b".into()])));
    let graph = apply(&graph, b).unwrap();
    let graph = apply(&graph, ab.clone()).unwrap();
    assert_eq!(
        apply(
            &graph,
            TaskNeedsProposed {
                proposal: "other".into(),
                ..ab
            }
        ),
        Err(GraphError::Pending)
    );
    assert_eq!(apply(&graph, ba.clone()), Err(GraphError::Cycle));
    let abandon = TaskNeedsAbandoned {
        proposal: "ab".into(),
        reason: "obsolete".into(),
    };
    let graph = apply(&graph, abandon.clone()).unwrap();
    assert_eq!(apply(&graph, abandon), Err(GraphError::AlreadyApplied));
    let graph = apply(&graph, ba).unwrap();
    let commit = TaskNeedsCommitted {
        proposal: "ba".into(),
        thread_position: 3,
    };
    let graph = apply(&graph, commit.clone()).unwrap();
    assert!(graph.as_ref().committed.is_empty() && graph.as_ref().abandoned.is_empty());
    assert_eq!(apply(&graph, commit), Err(GraphError::AlreadyApplied));
    let graph = apply(
        &graph,
        TaskRegistered {
            thread_position: 8,
            ..a
        },
    )
    .unwrap();
    assert_eq!(graph.row("a").unwrap().thread_position, 8);
}

#[test]
fn redelivering_a_pruned_proposal_preserves_the_latest_edges_and_position() {
    let mut graph = TaskGraph::default();
    for task in ["a", "b"] {
        graph = apply(
            &graph,
            TaskRegistered {
                task: task.into(),
                thread_position: 1,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let old = TaskNeedsProposed {
        proposal: "old".into(),
        task: "a".into(),
        needs: vec!["b".into()],
        expected_position: 1,
        ..Default::default()
    };
    let old_commit = TaskNeedsCommitted {
        proposal: "old".into(),
        thread_position: 2,
    };
    let later = TaskNeedsProposed {
        proposal: "later".into(),
        needs: vec![],
        expected_position: 2,
        ..old.clone()
    };
    graph = apply(&graph, old.clone()).unwrap();
    graph = apply(&graph, old_commit.clone()).unwrap();
    graph = apply(&graph, later).unwrap();
    graph = apply(
        &graph,
        TaskNeedsCommitted {
            proposal: "later".into(),
            thread_position: 3,
        },
    )
    .unwrap();
    TestCase::new()
        .given_state(graph.clone())
        .when(TaskGraphCommand(old.clone().into()))
        .then_error(GraphError::AlreadyApplied);
    TestCase::new()
        .given_state(graph.clone())
        .when(TaskGraphCommand(old_commit.clone().into()))
        .then_error(GraphError::AlreadyApplied);
    // A stale pair already present in an older stream must still replay safely.
    let replay = apply(&apply(&graph, old).unwrap(), old_commit).unwrap();
    assert_eq!(graph, replay);
}

#[test]
fn ambiguous_or_orphaned_graph_rows_fail_during_restore() {
    let row = TaskRegistered {
        task: "a".into(),
        ..Default::default()
    };
    let duplicate = TaskGraphStateSnapshot {
        tasks: vec![row.clone(), row],
        ..Default::default()
    };
    assert_eq!(TaskGraph::try_from(duplicate), Err(GraphError::Invalid));
    let missing = TaskGraphStateSnapshot {
        pending: vec![TaskNeedsProposed {
            task: "a".into(),
            proposal: "p".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(TaskGraph::try_from(missing), Err(GraphError::Invalid));
}
