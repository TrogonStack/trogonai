use super::*;
use trogonai_proto::board::tasks::v1::{TaskNeedsAbandoned, TaskNeedsCommitted};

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
