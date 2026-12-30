use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

use async_nats::jetstream::{self, stream::Stream};
use buffa::Message;
use trogonai_board_issues_proto::v1;

static MESSAGES: AtomicU64 = AtomicU64::new(1);

async fn publish(js: &jetstream::Context, subject: String, kind: &'static str, payload: Vec<u8>) -> Result<()> {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(
        "Nats-Msg-Id",
        format!(
            "019d0000-0000-7000-8000-{:012}",
            MESSAGES.fetch_add(1, Ordering::Relaxed)
        ),
    );
    headers.insert("Trogon-Event-Type", kind);
    headers.insert("Trogon-Header-actor", "owner");
    js.publish_with_headers(subject, headers, payload.into()).await?.await?;
    Ok(())
}

async fn event_types(stream: &Stream, subject: &str) -> Result<Vec<String>> {
    let mut types = Vec::new();
    let mut next = 1;
    loop {
        let message = match stream.get_first_raw_message_by_subject(subject, next).await {
            Ok(message) => message,
            Err(error) if error.kind() == jetstream::stream::RawMessageErrorKind::NoMessageFound => return Ok(types),
            Err(error) => return Err(error.into()),
        };
        types.push(
            message
                .headers
                .get("Trogon-Event-Type")
                .map_or_else(String::new, |kind| kind.as_str().to_owned()),
        );
        next = message.sequence + 1;
    }
}

const QUEUED: &str = "thr_01jd0000000000000000000059";

async fn queued_task(store: &Store) -> Result<()> {
    store
        .thread(
            A,
            &board_domain::thread::ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                actor: "planner".into(),
                thread_id: QUEUED.into(),
                idempotency_key: None,
                action: ThreadAction::CreateTask {
                    assignee: None,
                    channel: "dev".into(),
                    content: Content::default(),
                    labels: Default::default(),
                    needs: Default::default(),
                },
            },
        )
        .await?;
    Ok(())
}

async fn claims_queued_task(queue: &TaskQueue<'_>) -> Result<()> {
    let claim = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "poisoned-deletion".into(),
    };
    assert_eq!(
        Box::pin(queue.claim_next(A, &claim)).await?.map(|(thread, _)| thread),
        Some(QUEUED.to_owned())
    );
    Ok(())
}

async fn tombstone(js: &jetstream::Context, issue: &board_domain::issue::Issue) -> Result<()> {
    let ledger = format!("trogonai.board.v1.events.{A}.issue.issues");
    let deleted = v1::IssueDeleted {
        deleted: v1::DeletedIssue {
            id: issue.id.clone(),
            number: issue.number,
            revision: issue.revision + 1,
            channel: trogonai_board_proto::v1::ChannelPath { value: "dev".into() }.into(),
            actor: "owner".into(),
            principal: trogonai_board_proto::v1::Principal {
                kind: Some(trogonai_board_proto::v1::__buffa::oneof::principal::Kind::Person(
                    Box::new(trogonai_board_proto::v1::PrincipalId { value: "owner".into() }),
                )),
            }
            .into(),
            deleted_at_ms: 30,
        }
        .into(),
    };
    publish(js, ledger, "issue.deleted", deleted.encode_to_vec()).await
}

#[tokio::test]
async fn a_failing_deletion_catch_up_does_not_stop_task_rows() -> Result<()> {
    let broker = common::Server::start().await;
    let mut store = Store::open(broker.jetstream().await).await?;
    boards(&store, &owner()).await?;
    queued_task(&store).await?;
    store.fail_issue_deletion_catch_up();

    let queue = TaskQueue::open(&store).await?;
    Box::pin(queue.tick(A)).await?;
    claims_queued_task(&queue).await
}

#[tokio::test]
async fn unreadable_deletions_are_skipped_and_later_deletions_complete() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let who = owner();
    boards(&store, &who).await?;
    queued_task(&store).await?;
    let stuck = store.create_issue(A, &who, data("Stuck deletion"), None).await?;
    let later = store.create_issue(A, &who, data("Later deletion"), None).await?;
    let prefix = format!("trogonai.board.v1.events.{A}");
    publish(
        &js,
        format!("{prefix}.issue_deleted.{}", stuck.id),
        "issue.deletion_started",
        b"not a deletion step".to_vec(),
    )
    .await?;
    tombstone(&js, &stuck).await?;
    let mut unnamed = later.clone();
    unnamed.id = "not-a-thread".into();
    tombstone(&js, &unnamed).await?;
    tombstone(&js, &later).await?;

    let queue = TaskQueue::open(&store).await?;
    Box::pin(queue.tick(A)).await?;
    assert_eq!(
        event_types(&stream, &format!("{prefix}.issue_deleted.{}", later.id)).await?,
        [
            "issue.deletion_started",
            "issue.deletion_thread_fenced",
            "issue.deletion_artifacts_fenced",
            "issue.deleted",
        ]
    );
    claims_queued_task(&queue).await
}
