use super::*;
use crate::issues::{IssueLocation, TransferIdentity, TransferReceipt};
use crate::test_support::Server;
use anyhow::Context;
use buffa::Message;

const A: &str = "brd_01jd0000000000000000000050";
const B: &str = "brd_01jd0000000000000000000051";
const C: &str = "brd_01jd0000000000000000000052";
const ISSUE: &str = "iss_01jd0000000000000000000050";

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
        destination_step_id: None,
    })
}

async fn append_owner(store: &Store, head: u64, owner: &Transfer) -> Result<()> {
    let subject = format!("trogonai.board.v1.events.{}.issue_owner.{ISSUE}", owner.home);
    assert!(
        store
            .seed_fixture_event(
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
            .seed_fixture_event(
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
