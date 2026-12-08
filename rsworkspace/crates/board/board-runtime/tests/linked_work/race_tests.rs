use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Barrier;

/// Where the task's completion lands relative to `link_issue_work`.
#[derive(Clone, Copy, Debug)]
enum Order {
    /// After the link has read the task as active, before the link commits.
    BetweenReadAndCommit,
    /// After the link has returned.
    AfterLink,
    /// Released together with the link's commit, with no ordering between them.
    Concurrent,
}

async fn race(order: Order) -> Result<()> {
    let broker = common::Server::start().await;
    let store = Arc::new(Store::open(broker.jetstream().await).await?);
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    write(&store, &owner, TaskCommand::Claim { lease_ms: 60000 }, "claim").await?;

    let barrier = Arc::new(Barrier::new(2));
    let completion = tokio::spawn({
        let (store, owner, barrier) = (store.clone(), owner.clone(), barrier.clone());
        async move {
            barrier.wait().await;
            write(&store, &owner, TaskCommand::Complete { epoch: 1 }, "finish").await?;
            if matches!(order, Order::BetweenReadAndCommit) {
                barrier.wait().await;
            }
            Ok::<_, anyhow::Error>(())
        }
    });

    let first_verify = Arc::new(AtomicBool::new(true));
    let link = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: issue.revision,
            },
            |_, _, _| {
                let (barrier, first_verify) = (barrier.clone(), first_verify.clone());
                async move {
                    if first_verify.swap(false, Ordering::SeqCst) {
                        match order {
                            Order::BetweenReadAndCommit => {
                                barrier.wait().await;
                                barrier.wait().await;
                            }
                            Order::Concurrent => {
                                barrier.wait().await;
                            }
                            Order::AfterLink => {}
                        }
                    }
                    Ok(caller(false))
                }
            },
        )
        .await?;
    if matches!(order, Order::AfterLink) {
        barrier.wait().await;
    }
    completion.await??;

    assert!(
        store
            .read_thread(BOARD, &owner, TASK)
            .await?
            .task()
            .is_some_and(|task| task.status().is_completed()),
        "{order:?}: the task finished"
    );
    let work = store.list_issue_work(BOARD, &owner, &issue.id).await?;
    assert_eq!(work.len(), 1, "{order:?}: one link");
    assert_eq!(
        work[0].state,
        WorkState::Completed,
        "{order:?}: the link must not stay active on a finished task"
    );
    let settled = store.get_issue(BOARD, &owner, &issue.id).await?;
    assert_eq!(
        settled.data.status,
        IssueStatus::Done,
        "{order:?}: the link closed the issue"
    );
    assert_eq!(
        settled.revision,
        link.issue_revision + 1,
        "{order:?}: reconciliation lands exactly once after the link"
    );
    Ok(())
}

#[tokio::test]
async fn a_link_racing_task_completion_is_reconciled_exactly_once_in_every_interleaving() -> Result<()> {
    race(Order::BetweenReadAndCommit).await?;
    race(Order::AfterLink).await?;
    for _ in 0..4 {
        race(Order::Concurrent).await?;
    }
    Ok(())
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn interrupted_link_commit_is_repaired_once_after_restart() -> Result<()> {
    let broker = common::Server::start().await;
    let mut store = Store::open(broker.jetstream().await).await?;
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    write(&store, &owner, TaskCommand::Claim { lease_ms: 60000 }, "claim").await?;
    store.interrupt_after_link_commit();
    let result = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: issue.revision,
            },
            |_, _, _| async {
                write(&store, &owner, TaskCommand::Complete { epoch: 1 }, "finish").await?;
                TaskQueue::open(&store).await?.tick(BOARD).await?;
                Ok(caller(false))
            },
        )
        .await;
    assert!(result.is_err());
    let links = store.list_issue_work(BOARD, &owner, &issue.id).await?;
    assert_eq!(links[0].state, WorkState::Active);
    drop(store);
    for replay in [false, true] {
        if replay {
            // Replay the link as if the repair committed just before checkpoint persistence.
            let checkpoints = broker.jetstream().await.get_key_value("board-snapshots").await?;
            let key = format!("board.work-links.v1.{BOARD}");
            assert!(checkpoints.get(&key).await?.is_some());
            checkpoints.delete(key).await?;
        }
        let reopened = Store::open(broker.jetstream().await).await?;
        TaskQueue::open(&reopened).await?.tick(BOARD).await?;
        let repaired = reopened.list_issue_work(BOARD, &owner, &issue.id).await?;
        assert_eq!(repaired[0].state, WorkState::Completed);
        let settled = reopened.get_issue(BOARD, &owner, &issue.id).await?;
        assert_eq!(settled.data.status, IssueStatus::Done);
        assert_eq!(settled.revision, links[0].issue_revision + 1);
    }
    Ok(())
}
