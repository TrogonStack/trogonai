use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

use async_nats::jetstream::{self, stream::Stream};
use buffa::Message;
use trogonai_proto::issues::v1;

const TOMBSTONE: &[u8] =
    include_bytes!("../../../../platform/trogonai-proto/src/issues/codec/fixtures/issue.deleted.json");

/// How a store wrote the deletion of an issue before the deletion process manager.
#[derive(Clone, Copy)]
enum Era {
    /// Atomic JSON batch, before the protobuf migration.
    Json,
    /// Protobuf records, one subject per append, as origin/main writes them.
    Protobuf,
}

struct Legacy {
    ledger: Vec<u8>,
    marker: Vec<u8>,
    thread_fence: Vec<u8>,
    artifacts_fence: Vec<u8>,
}

fn legacy(era: Era, issue: &board_domain::issue::Issue) -> Result<Legacy> {
    let revision = issue.revision + 1;
    Ok(match era {
        Era::Json => {
            let mut tombstone: serde_json::Value = serde_json::from_slice(TOMBSTONE)?;
            tombstone["id"] = issue.id.clone().into();
            tombstone["number"] = issue.number.into();
            tombstone["revision"] = revision.into();
            let tombstone = serde_json::to_vec(&tombstone)?;
            Legacy {
                ledger: tombstone.clone(),
                marker: tombstone,
                thread_fence: serde_json::to_vec(&serde_json::json!({"board": A, "channel": "dev"}))?,
                artifacts_fence: serde_json::to_vec(&issue.id)?,
            }
        }
        Era::Protobuf => {
            let mut tombstone = trogonai_proto::issues::decode_legacy_tombstone(TOMBSTONE)?;
            tombstone.id.clone_from(&issue.id);
            tombstone.number = issue.number;
            tombstone.revision = revision;
            Legacy {
                ledger: v1::IssueDeleted {
                    deleted: tombstone.clone().into(),
                }
                .encode_to_vec(),
                marker: tombstone.encode_to_vec(),
                thread_fence: v1::IssueLocation {
                    board: A.into(),
                    id: "dev".into(),
                    number: 0,
                }
                .encode_to_vec(),
                artifacts_fence: v1::IssueLocation {
                    board: A.into(),
                    id: issue.id.clone(),
                    number: issue.number,
                }
                .encode_to_vec(),
            }
        }
    })
}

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

async fn a_legacy_deletion_marker_replays_as_a_completed_process(era: Era) -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let who = owner();
    boards(&store, &who).await?;
    let issue = store.create_issue(A, &who, data("Legacy deletion"), None).await?;
    let records = legacy(era, &issue)?;
    let prefix = format!("trogonai.board.v1.events.{A}");
    let marker = format!("{prefix}.issue_deleted.{}", issue.id);
    let thread = format!("{prefix}.thread.{}", issue.id);
    let artifacts = format!("{prefix}.artifacts.artifacts-{}", issue.id);
    publish(&js, format!("{prefix}.issue.issues"), "issue.deleted", records.ledger).await?;
    publish(&js, marker.clone(), "issue.deleted", records.marker).await?;
    publish(&js, thread.clone(), "issue.deletion_fence", records.thread_fence).await?;
    publish(&js, artifacts.clone(), "issue.deletion_fence", records.artifacts_fence).await?;

    let queue = TaskQueue::open(&store).await?;
    Box::pin(queue.tick(A)).await?;
    let decided = store.deleted_issue(A, &who, &issue.id).await?;
    assert_eq!(decided.deleted_at_ms, 30);
    assert_eq!(decided.revision, issue.revision + 1);
    let replayed = store.delete_issue(A, &who, &issue.id, issue.revision).await?;
    assert_eq!(replayed.deleted_at_ms, decided.deleted_at_ms);
    assert_eq!(replayed.revision, decided.revision);
    assert_eq!(event_types(&stream, &marker).await?, ["issue.deleted"]);
    for subject in [&thread, &artifacts] {
        assert_eq!(
            event_types(&stream, subject).await?.last().unwrap(),
            "issue.deletion_fence"
        );
        assert_eq!(
            event_types(&stream, subject)
                .await?
                .iter()
                .filter(|kind| *kind == "issue.deletion_fence")
                .count(),
            1
        );
    }

    // Catch-up moved past the legacy deletion: a later deletion still completes.
    let later = store.create_issue(A, &who, data("Later deletion"), None).await?;
    store.delete_issue(A, &who, &later.id, later.revision).await?;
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
    Ok(())
}

#[tokio::test]
async fn a_json_deletion_marker_replays_as_a_completed_process() -> Result<()> {
    a_legacy_deletion_marker_replays_as_a_completed_process(Era::Json).await
}

#[tokio::test]
async fn a_protobuf_deletion_marker_replays_as_a_completed_process() -> Result<()> {
    a_legacy_deletion_marker_replays_as_a_completed_process(Era::Protobuf).await
}

const QUEUED: &str = "thr-01jd0000000000000000000059";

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
    publish(js, ledger, "issue.deleted", legacy(Era::Protobuf, issue)?.ledger).await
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
