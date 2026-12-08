use super::*;
use crate::{Store, test_support::Server};
use board_domain::{
    board::{BoardAction, BoardCommand},
    thread::{Content, Labels},
};

#[tokio::test]
async fn obsolete_proposals_abandon_and_unchanged_rejections_first_fence_the_thread() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let id = "thr-01jd0000000000000000000001";
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Create { name: "graph".into() },
        })
        .await
        .unwrap();
    let create = ThreadCommand {
        actor: "worker".into(),
        thread_id: id.into(),
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        idempotency_key: None,
        action: ThreadAction::CreateTask {
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
            needs: Default::default(),
            assignee: None,
        },
    };
    let made = store.thread(board, &create).await.unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    queue
        .record_graph(
            board,
            v1::TaskRegistered {
                task: id.into(),
                needs: vec![],
                thread_position: made.stream_position.as_u64(),
            },
        )
        .await
        .unwrap();
    let noop = ThreadCommand {
        action: ThreadAction::Task {
            command: TaskCommand::SetNeeds {
                needs: Default::default(),
                completed: Default::default(),
            },
            now_ms: 1,
        },
        idempotency_key: Some("noop".into()),
        ..create
    };
    let rejected = v1::TaskNeedsProposed {
        proposal: "rejected".into(),
        task: id.into(),
        actor: noop.actor.clone(),
        key: "noop".into(),
        frozen_command: serde_json::to_vec(&noop).unwrap().into(),
        expected_position: made.stream_position.as_u64(),
        ..Default::default()
    };
    queue.record_graph(board, rejected.clone()).await.unwrap();
    assert!(queue.finish_proposal(board, &rejected).await.unwrap().is_none());
    let fenced = store.observe_thread(board, id).await.unwrap();
    assert!(
        fenced
            .state
            .receipt(&noop.actor, "board.graph.close.rejected")
            .is_some()
    );
    let obsolete = v1::TaskNeedsProposed {
        proposal: "obsolete".into(),
        ..rejected
    };
    queue.record_graph(board, obsolete.clone()).await.unwrap();
    assert!(queue.finish_proposal(board, &obsolete).await.unwrap().is_none());
    assert_eq!(store.observe_thread(board, id).await.unwrap().position, fenced.position);
    let graph = store
        .state::<TaskGraph, v1::TaskGraphEvent>(board, Family::TaskGraph, "graph")
        .await
        .unwrap();
    assert!(graph.0.pending.is_empty());
    assert_eq!(graph.0.abandoned, ["rejected", "obsolete"]);
}
