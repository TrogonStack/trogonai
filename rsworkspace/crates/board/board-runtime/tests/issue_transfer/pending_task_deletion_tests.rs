use super::*;
use board_domain::{task::TaskCommand, thread::ThreadCommand};
use board_runtime::tasks::TaskInterruption;

async fn enrolled(store: &Store, who: &Caller, title: &str) -> Result<board_domain::issue::Issue> {
    let issue = store.create_issue(A, who, data(title), None).await?;
    store
        .write_message(A, who, &issue.thread_id, None, ThreadAction::AttachTask)
        .await?;
    Ok(issue)
}

#[tokio::test]
async fn pending_task_deletion_releases_pin() -> Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    let doomed = enrolled(&store, &who, "pinned").await?;
    let mut interrupted = TaskQueue::open(&store).await?;
    interrupted.interrupt_at(TaskInterruption::AfterPin);
    let request = ClaimNext {
        actor: who.actor(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60000,
        wait_ms: 0,
        idempotency_key: "recover".into(),
    };
    assert!(
        interrupted
            .claim_next(A, &request)
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted after claim pin")
    );
    store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
    let next = enrolled(&store, &who, "next").await?;
    let outcome = TaskQueue::open(&store).await?.claim_next(A, &request).await;
    assert!(
        matches!(outcome, Ok(Some((ref id, _))) if id == &next.thread_id),
        "{outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn pending_task_deletion_settles_expiry() -> Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    let doomed = enrolled(&store, &who, "expiring").await?;
    store
        .write_message(
            A,
            &who,
            &doomed.thread_id,
            None,
            ThreadAction::Task {
                command: TaskCommand::Claim { lease_ms: 10 },
                now_ms: 1,
            },
        )
        .await?;
    let mut interrupted = TaskQueue::open(&store).await?;
    interrupted.interrupt_at(TaskInterruption::AfterExpiryPlan);
    assert!(
        interrupted
            .tick(A)
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted after expiry plan")
    );
    store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
    let result = TaskQueue::open(&store).await?.tick(A).await;
    assert!(result.is_ok(), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn pending_task_deletion_abandons_graph_proposal() -> Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = owner();
    boards(&store, &who).await?;
    let doomed = enrolled(&store, &who, "dependent").await?;
    let need = enrolled(&store, &who, "prerequisite").await?;
    let command = ThreadCommand {
        actor: who.actor(),
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: doomed.thread_id.clone(),
        idempotency_key: Some("edit".into()),
        action: ThreadAction::Task {
            command: TaskCommand::SetNeeds {
                needs: [need.thread_id].into(),
                completed: Default::default(),
            },
            now_ms: 1,
        },
    };
    let mut interrupted = TaskQueue::open(&store).await?;
    interrupted.interrupt_at(TaskInterruption::AfterProposal);
    assert!(
        interrupted
            .interruptible_graph_command(A, &command)
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted after graph")
    );
    store.delete_issue(A, &who, &doomed.id, doomed.revision).await?;
    let result = TaskQueue::open(&store).await?.tick(A).await;
    assert!(result.is_ok(), "{result:?}");
    let graph = format!("trogonai.board.v1.events.{A}.task_graph.graph");
    let record = server
        .jetstream()
        .await
        .get_stream("BOARD_EVENTS")
        .await?
        .get_last_raw_message_by_subject(&graph)
        .await?;
    assert_eq!(
        record.headers.get("Trogon-Event-Type").map(|v| v.as_str()),
        Some("trogonai.board.tasks.v1.TaskNeedsAbandoned")
    );
    let abandoned =
        <trogonai_board_coordination_proto::tasks::v1::TaskNeedsAbandoned as buffa::Message>::decode_from_slice(
            &record.payload,
        )?;
    assert_eq!(abandoned.reason, "deleted");
    Ok(())
}
