use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Barrier;
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, Headers};
use trogon_std::{NowV7, UuidV7Generator};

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
            let result = write(&store, &owner, TaskCommand::Complete { epoch: 1 }, "finish").await;
            if matches!(order, Order::BetweenReadAndCommit) {
                barrier.wait().await;
            }
            result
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
            .read_thread(BOARD, &owner, THREAD)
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
    let revision = interrupted_link(&mut store, &owner, &issue.id, issue.revision).await?;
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
        assert_eq!(settled.revision, revision + 1);
    }
    Ok(())
}

#[cfg(feature = "test-support")]
async fn interrupted_link(store: &mut Store, owner: &Caller, issue: &str, revision: u64) -> Result<u64> {
    write(store, owner, TaskCommand::Claim { lease_ms: 60000 }, "claim").await?;
    store.interrupt_after_link_commit();
    let result = store
        .link_issue_work(
            BOARD,
            owner,
            LinkRequest {
                issue_id: issue,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: revision,
            },
            |_, _, _| async {
                write(store, owner, TaskCommand::Complete { epoch: 1 }, "finish").await?;
                TaskQueue::open(store).await?.tick(BOARD).await?;
                Ok(caller(false))
            },
        )
        .await;
    assert!(result.is_err());
    let links = store.list_issue_work(BOARD, owner, issue).await?;
    let link = links.iter().find(|link| link.task_id == TASK).unwrap();
    assert_eq!(link.state, WorkState::Active);
    Ok(link.issue_revision)
}

#[cfg(feature = "test-support")]
#[tokio::test]
async fn a_missing_linked_task_does_not_block_later_links() -> Result<()> {
    const MISSING: &str = "thr_01jd0000000000000000000002";
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let mut store = Store::open(js.clone()).await?;
    let owner = caller(false);
    let issue = setup(&store, &owner).await?;
    create_task(&store, &owner, MISSING).await?;
    let first = store
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: &board_domain::board::thread_task_id(MISSING).unwrap(),
                kind: WorkKind::Execution,
                closes_issue: false,
                if_revision: issue.revision,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await?;
    let good_revision = interrupted_link(&mut store, &owner, &issue.id, first.issue_revision).await?;
    js.get_stream("BOARD_EVENTS")
        .await?
        .purge()
        .filter(format!("trogonai.board.v1.events.{BOARD}.thread.{MISSING}"))
        .await?;
    js.get_key_value("board-snapshots")
        .await?
        .delete(format!("board.work-links.v1.{BOARD}"))
        .await?;
    TaskQueue::open(&store).await?.tick(BOARD).await?;
    let settled = store.get_issue(BOARD, &owner, &issue.id).await?;
    assert_eq!(settled.data.status, IssueStatus::Done);
    assert_eq!(settled.revision, good_revision + 1);
    Ok(())
}

#[tokio::test]
async fn task_rows_advance_when_the_work_link_checkpoint_is_unreadable() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    setup(&store, &caller(false)).await?;
    let checkpoints = js.get_key_value("board-snapshots").await?;
    let key = format!("board.work-links.v1.{BOARD}");
    checkpoints.put(&key, vec![0xff].into()).await?;
    let high = js
        .get_stream("BOARD_EVENTS")
        .await?
        .get_info()
        .await?
        .state
        .last_sequence;
    TaskQueue::open(&store).await?.tick(BOARD).await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let mut last_thread_event = 0;
    loop {
        match stream
            .raw_message_builder()
            .sequence(last_thread_event + 1)
            .next_by_subject("trogonai.board.v1.events.*.thread.*")
            .send()
            .await
        {
            Ok(raw) if raw.sequence <= high => last_thread_event = raw.sequence,
            Ok(_) => break,
            Err(e) if e.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    assert!(last_thread_event > 0);
    let reactor = format!("trogonai.board.v1.events.{BOARD}.task_reactor.reactor");
    let mut settled = 0;
    let mut next = 1;
    loop {
        let raw = match stream
            .raw_message_builder()
            .sequence(next)
            .next_by_subject(reactor.as_str())
            .send()
            .await
        {
            Ok(raw) => raw,
            Err(e) if e.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => break,
            Err(e) => return Err(e.into()),
        };
        let kind = raw.headers.get("Trogon-Event-Type").map(|v| v.as_str().to_owned());
        let source_sequence = match kind.as_deref() {
            Some("trogonai.board.tasks.v1.ReactionCheckpoint") => Some(
                <trogonai_board_coordination_proto::tasks::v1::ReactionCheckpoint as buffa::Message>::decode_from_slice(
                    &raw.payload,
                )?
                .source_sequence,
            ),
            Some("trogonai.board.tasks.v1.ReactionSettled") => Some(
                <trogonai_board_coordination_proto::tasks::v1::ReactionSettled as buffa::Message>::decode_from_slice(&raw.payload)?
                    .source_sequence,
            ),
            _ => None,
        };
        settled = settled.max(source_sequence.unwrap_or_default());
        next = raw.sequence + 1;
    }
    assert!(settled >= last_thread_event);
    assert_eq!(checkpoints.get(&key).await?.unwrap().as_ref(), &[0xff]);
    Ok(())
}

#[tokio::test]
async fn an_undecodable_mutation_is_checkpointed() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let event = Event {
        id: UuidV7Generator.now_v7().into(),
        r#type: "issue.updated".into(),
        headers: Headers::from_entries([("actor", "holder")])?,
        content: b"{".to_vec(),
    };
    let position = append_stream(
        &js,
        StreamSubject::new(format!("trogonai.board.v1.events.{BOARD}.issue.issues"))?,
        Some(0),
        &[event],
    )
    .await?;
    TaskQueue::open(&store).await?.tick(BOARD).await?;
    let checkpoints = js.get_key_value("board-snapshots").await?;
    let cursor = checkpoints.get(format!("board.work-links.v1.{BOARD}")).await?.unwrap();
    assert_eq!(cursor.as_ref(), position.as_u64().to_be_bytes());
    Ok(())
}
