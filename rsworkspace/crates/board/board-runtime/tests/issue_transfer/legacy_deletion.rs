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
