use super::*;
use crate::issues::{IssueLocation, TransferIdentity, TransferReceipt};
use crate::test_support::Server;
use anyhow::Context;
use buffa::Message;

const A: &str = "brd-01jd0000000000000000000050";
const B: &str = "brd-01jd0000000000000000000051";
const C: &str = "brd-01jd0000000000000000000052";
const ISSUE: &str = "thr-01jd0000000000000000000050";

fn moved(home: &str, source: &str, destination: &str, revision: u64) -> Result<Transfer> {
    let location = |board: &str| IssueLocation {
        board: board.into(),
        id: ISSUE.into(),
        number: 1,
    };
    let identity = TransferIdentity::new(location(source), destination, "owner", "move", None)?;
    Ok(Transfer {
        receipt: TransferReceipt {
            transfer_id: identity.id(),
            source: identity.source,
            destination: location(destination),
            revision,
        },
        home: home.into(),
        home_number: 1,
        channel: "dev".parse()?,
        actor: identity.actor,
        key: identity.key,
        expected: None,
    })
}

async fn append_owner(store: &Store, head: u64, owner: &Transfer) -> Result<()> {
    let subject = format!("trogonai.board.v1.events.{}.issue_owner.{ISSUE}", owner.home);
    assert!(
        store
            .append_board_event_at(
                head,
                subject,
                "issue.owner",
                &owner.actor,
                transfer_to_proto(owner).encode_to_vec()
            )
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn incoming_projection_keeps_qualified_owners_at_sparse_global_heads() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let first = moved(A, A, C, 2)?;
    let second = moved(B, B, C, 2)?;
    for head in 0..31 {
        append_owner(&store, head, &first).await?;
    }
    assert!(
        store
            .append_board_event_at(
                31,
                format!("trogonai.board.v1.events.{A}.other.record"),
                "other",
                "owner",
                vec![]
            )
            .await?
    );
    append_owner(&store, 32, &second).await?;
    append_owner(&store, 33, &moved(A, C, A, 3)?).await?;

    let sparse = store.issue_projection::<IncomingTransfers>(32).await?;
    assert_eq!(
        sparse.owners.into_values().collect::<Vec<_>>(),
        std::slice::from_ref(&first)
    );
    assert!(store.snapshots.get(IncomingTransfers::KEY).await?.is_none());
    let both = store.issue_projection::<IncomingTransfers>(33).await?;
    assert_eq!(
        both.owners.into_values().collect::<Vec<_>>(),
        [first.clone(), second.clone()]
    );
    let entry = store
        .snapshots
        .entry(IncomingTransfers::KEY)
        .await?
        .context("missing threshold snapshot")?;
    let encoded = trogon_decider_runtime::snapshot::EncodedSnapshot::from_bytes(&entry.value)?;
    assert_eq!(encoded.position.as_u64(), 33);

    let earlier = store.issue_projection::<IncomingTransfers>(32).await?;
    assert_eq!(earlier.owners.into_values().collect::<Vec<_>>(), [first]);
    assert_eq!(
        store.snapshots.entry(IncomingTransfers::KEY).await?.unwrap().revision,
        entry.revision
    );
    assert_eq!(store.incoming_transfers(C).await?, [second]);
    assert!(store.incoming_transfers(A).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn deployed_transfer_projection_seeds_only_reads_at_or_after_its_cursor() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .snapshots
        .put(
            IncomingTransfers::KEY,
            include_bytes!("../../projection/fixtures/tenant.issue_transfers.v1.json")
                .as_slice()
                .into(),
        )
        .await?;
    assert!(store.issue_projection::<IncomingTransfers>(0).await?.owners.is_empty());
    let projection = store.issue_projection::<IncomingTransfers>(1).await?;
    let restored = projection
        .owners
        .values()
        .next()
        .context("missing deployed transfer owner")?;
    assert_eq!(restored.receipt.source.board, A);
    assert_eq!(restored.receipt.destination.board, B);
    assert_eq!(restored.receipt.transfer_id, restored.identity().id());
    Ok(())
}

#[tokio::test]
async fn deployed_transfer_routes_message_and_task_history_to_the_current_owner() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let history = format!("trogonai.board.v1.events.{A}.thread.{ISSUE}");
    for (index, (tag, record)) in [
        (
            "message.posted",
            include_str!(
                "../../../../../../platform/trogonai-proto/src/board/threads/codec/fixtures/message.posted.json"
            ),
        ),
        (
            "task.attached",
            include_str!(
                "../../../../../../platform/trogonai-proto/src/board/threads/codec/fixtures/task.attached.json"
            ),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut event: serde_json::Value = serde_json::from_str(record)?;
        event["thread_id"] = ISSUE.into();
        event["message"]["id"] = ISSUE.into();
        event["message"]["revision"] = (index as u64 + 1).into();
        assert!(
            store
                .append_board_event_at(index as u64, history.clone(), tag, "ada", serde_json::to_vec(&event)?)
                .await?
        );
    }
    let projection: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../projection/fixtures/tenant.issue_transfers.v1.json"
    ))?;
    let owner = &projection["state"][format!("{A}/{ISSUE}")];
    for (head, board) in [(2, A), (3, B)] {
        assert!(
            store
                .append_board_event_at(
                    head,
                    format!("trogonai.board.v1.events.{board}.issue_home.{ISSUE}"),
                    "issue.home",
                    "owner",
                    serde_json::to_vec(A)?
                )
                .await?
        );
    }
    assert!(
        store
            .append_board_event_at(
                4,
                format!("trogonai.board.v1.events.{A}.issue_owner.{ISSUE}"),
                "issue.owner",
                "owner",
                serde_json::to_vec(owner)?
            )
            .await?
    );
    assert_eq!(store.issue_storage_home(B, ISSUE).await?, A);
    assert!(store.thread_state(A, ISSUE).await?.root().is_none());
    let snapshot_key = format!("read.v1.{B}.{ISSUE}");
    let old = trogon_decider_runtime::snapshot::EncodedSnapshot::new(
        "board.thread.v1",
        trogon_decider_runtime::StreamPosition::try_new(1)?,
        b"{}".to_vec(),
    );
    store.snapshots.put(&snapshot_key, old.into_bytes()?.into()).await?;
    let restored = store.thread_state(B, ISSUE).await?;
    let cached = store
        .snapshots
        .get(&snapshot_key)
        .await?
        .context("missing rebuilt thread snapshot")?;
    let cached = trogon_decider_runtime::snapshot::EncodedSnapshot::from_bytes(&cached)?;
    assert_ne!(cached.r#type, "board.thread.v1");
    assert_eq!(cached.position.as_u64(), 2);
    assert!(restored.message(ISSUE).is_some());
    assert!(restored.task().is_some());
    Ok(())
}
