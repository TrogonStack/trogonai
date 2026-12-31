use super::*;
use anyhow::Context;
use async_nats::jetstream::{self, kv};
use buffa::Message;
use trogon_decider_runtime::{
    StreamPosition,
    snapshot::{EncodedSnapshot, decode_snapshot},
};
use trogon_std::{NowV7, UuidV7Generator};
use trogonai_board_issues_proto::state_v1;

const DUPLICATES: &str = "tenant.issue_duplicates.v2";
const OWNERS: &str = "tenant.issue_transfers.v1";
const DUPLICATE_TYPE: &str = "trogonai.board.issues.state.v1.DuplicateLinksSnapshot";
const OWNER_TYPE: &str = "trogonai.board.issues.state.v1.IncomingTransfersSnapshot";

async fn replay_copies(js: &jetstream::Context, subject: &str, count: usize) -> Result<u64> {
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let record = stream.get_last_raw_message_by_subject(subject).await?;
    let mut position = record.sequence;
    for _ in 0..count {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Nats-Msg-Id", UuidV7Generator.now_v7().to_string());
        headers.insert(
            "Trogon-Event-Type",
            record.headers.get("Trogon-Event-Type").unwrap().clone(),
        );
        position = js
            .publish_with_headers(subject.to_owned(), headers, record.payload.clone())
            .await?
            .await?
            .sequence;
    }
    Ok(position)
}

async fn cached(bucket: &kv::Store, key: &str, kind: &str, position: u64) -> Result<(u64, EncodedSnapshot)> {
    let entry = bucket.entry(key).await?.context("missing projection snapshot")?;
    let encoded = EncodedSnapshot::from_bytes(&entry.value).context("expected a typed snapshot envelope")?;
    assert_eq!(encoded.r#type, kind);
    assert_eq!(encoded.position.as_u64(), position);
    Ok((entry.revision, encoded))
}

fn invalid_snapshots(kind: &str, other_type: &str, position: u64) -> Result<Vec<Vec<u8>>> {
    let cursor = StreamPosition::try_new(position)?;
    Ok(vec![
        b"broken envelope".to_vec(),
        EncodedSnapshot::new(kind, cursor, vec![0xff]).into_bytes()?,
        EncodedSnapshot::new(other_type, cursor, vec![]).into_bytes()?,
        EncodedSnapshot::new(kind, StreamPosition::try_new(position + 1000)?, vec![]).into_bytes()?,
    ])
}

#[tokio::test]
async fn duplicate_projection_snapshot_rebuilds_and_tracks_a_return() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    boards(&store, &who).await?;
    let canonical = store.create_issue(A, &who, data("Canonical"), None).await?;
    let duplicate = store.create_issue(A, &who, data("Duplicate"), None).await?;
    store
        .change_scoped_relationship(
            A,
            &all,
            &duplicate.id,
            RelationshipAction::MarkDuplicate {
                canonical: canonical.id.clone(),
            },
        )
        .await?;
    store.transfer_issue(A, &all, &canonical.id, B, None, "move").await?;
    let filler = store.create_issue(A, &who, data("Other issue"), None).await?;
    for n in 0..32 {
        store
            .update_issue(
                A,
                &who,
                &filler.id,
                None,
                vec![board_domain::issue::IssueChange::Title(format!("Edit {n}"))],
                None,
            )
            .await?;
    }
    let position = js
        .get_stream("BOARD_EVENTS")
        .await?
        .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.{A}.issue.issues"))
        .await?
        .sequence;
    let bucket = js.get_key_value("board-snapshots").await?;
    bucket.delete(DUPLICATES).await?;

    let read = || store.scoped_relationships(A, &all, &duplicate.id);
    let cold = read().await?;
    assert_eq!(cold.duplicate_of, Some(format!("{B}/{}", canonical.id)));
    let (revision, encoded) = cached(&bucket, DUPLICATES, DUPLICATE_TYPE, position).await?;
    let saved = decode_snapshot::<state_v1::DuplicateLinksSnapshot>(encoded)?.payload;
    let link = state_v1::IssueLink {
        source_issue_id: format!("{A}/{}", duplicate.id),
        target_issue_id: format!("{B}/{}", canonical.id),
    };
    let alias = state_v1::IssueLink {
        source_issue_id: format!("{A}/{}", canonical.id),
        target_issue_id: link.target_issue_id.clone(),
    };
    assert_eq!(saved.links, std::slice::from_ref(&link));
    assert_eq!(saved.aliases, std::slice::from_ref(&alias));
    assert_eq!(read().await?, cold);
    assert_eq!(cached(&bucket, DUPLICATES, DUPLICATE_TYPE, position).await?.0, revision);
    let mut broken = invalid_snapshots(DUPLICATE_TYPE, OWNER_TYPE, position)?;
    for payload in [
        state_v1::DuplicateLinksSnapshot {
            links: vec![
                link.clone(),
                state_v1::IssueLink {
                    source_issue_id: link.target_issue_id.clone(),
                    target_issue_id: link.source_issue_id.clone(),
                },
            ],
            aliases: vec![],
        },
        state_v1::DuplicateLinksSnapshot {
            links: vec![link.clone(), link.clone()],
            aliases: vec![],
        },
        state_v1::DuplicateLinksSnapshot {
            links: vec![state_v1::IssueLink {
                source_issue_id: duplicate.id.clone(),
                target_issue_id: link.target_issue_id.clone(),
            }],
            aliases: vec![],
        },
        state_v1::DuplicateLinksSnapshot {
            links: vec![state_v1::IssueLink {
                source_issue_id: link.source_issue_id.clone(),
                target_issue_id: alias.source_issue_id.clone(),
            }],
            aliases: vec![alias],
        },
    ] {
        broken.push(
            EncodedSnapshot::new(
                DUPLICATE_TYPE,
                StreamPosition::try_new(position)?,
                payload.encode_to_vec(),
            )
            .into_bytes()?,
        );
    }
    for invalid in broken {
        let invalid_revision = bucket.put(DUPLICATES, invalid.into()).await?;
        assert_eq!(read().await?, cold);
        assert!(cached(&bucket, DUPLICATES, DUPLICATE_TYPE, position).await?.0 > invalid_revision);
    }
    store
        .update_scoped_issue(
            A,
            &all,
            &duplicate.id,
            None,
            vec![board_domain::issue::IssueChange::Title("Edited duplicate".into())],
            None,
        )
        .await?;
    assert_eq!(read().await?.duplicate_of, cold.duplicate_of);
    store.transfer_issue(B, &all, &canonical.id, A, None, "return").await?;
    assert_eq!(read().await?.duplicate_of, Some(canonical.id.clone()));
    assert_eq!(
        store.scoped_relationships(A, &all, &canonical.id).await?.duplicates,
        std::slice::from_ref(&duplicate.id)
    );
    Ok(())
}

#[tokio::test]
async fn incoming_projection_snapshot_rebuilds_at_each_stores_position() -> Result<()> {
    let (first, second) = tokio::join!(common::Server::start(), common::Server::start());
    let (a, b) = (first.jetstream().await, second.jetstream().await);
    let store = Store::open(a.clone())
        .await?
        .with_board_routes([(B.to_owned(), b.clone())])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    for board in [A, B] {
        store
            .for_board(board)
            .await?
            .mutate_board(board, &who, BoardAction::Create { name: board.into() })
            .await?;
    }
    let issue = store.create_issue(A, &who, data("Incoming thread"), None).await?;
    reply(&store, &who, A, &issue.thread_id, TRANSFER_COMMENT, "Incoming reply").await?;
    let receipt = store.transfer_issue(A, &all, &issue.id, B, None, "move").await?;
    let subject = format!("trogonai.board.v1.events.{A}.issue_owner.{}", issue.id);
    let channel = "dev".parse()?;
    let mut positions = Vec::new();
    for (js, count) in [(&a, 32), (&b, 64)] {
        let position = replay_copies(js, &subject, count).await?;
        positions.push(position);
        let bucket = js.get_key_value("board-snapshots").await?;
        bucket.delete(OWNERS).await?;
        let local = Store::open(js.clone()).await?;
        let lookups = Lookups::open(&local).await?;
        let channels = [&channel];
        let read = || lookups.thread_candidates(B, &channels);
        let cold = read().await?;
        assert!(cold.contains(&issue.thread_id));
        let (revision, encoded) = cached(&bucket, OWNERS, OWNER_TYPE, position).await?;
        let saved = decode_snapshot::<state_v1::IncomingTransfersSnapshot>(encoded)?.payload;
        assert_eq!(saved.owners.len(), 1);
        let owner = &saved.owners[0];
        assert_eq!(owner.home, A);
        assert_eq!(owner.receipt.destination.board, B);
        assert_eq!(owner.receipt.destination.id, issue.id);
        assert_eq!(owner.receipt.transfer_id, receipt.transfer_id.to_string());
        assert_eq!(read().await?, cold);
        assert_eq!(cached(&bucket, OWNERS, OWNER_TYPE, position).await?.0, revision);
        let mut broken = invalid_snapshots(OWNER_TYPE, DUPLICATE_TYPE, position)?;
        let mut inconsistent = owner.clone();
        inconsistent.receipt.modify(|receipt| receipt.revision = 0);
        for owners in [vec![owner.clone(), owner.clone()], vec![inconsistent]] {
            let payload = state_v1::IncomingTransfersSnapshot { owners }.encode_to_vec();
            broken.push(EncodedSnapshot::new(OWNER_TYPE, StreamPosition::try_new(position)?, payload).into_bytes()?);
        }
        for invalid in broken {
            let invalid_revision = bucket.put(OWNERS, invalid.into()).await?;
            assert_eq!(read().await?, cold);
            assert!(cached(&bucket, OWNERS, OWNER_TYPE, position).await?.0 > invalid_revision);
        }
    }
    assert_ne!(positions[0], positions[1]);
    let destination = store.for_board(B).await?;
    let lookups = Lookups::open(destination).await?;
    assert!(
        lookups
            .threads(B, &who.access, &channel, 5)
            .await?
            .iter()
            .any(|thread| thread.thread == issue.thread_id)
    );
    assert_eq!(
        lookups
            .message(B, &who.access, TRANSFER_COMMENT)
            .await?
            .context("missing transferred message")?
            .thread,
        issue.thread_id
    );
    store.transfer_issue(B, &all, &issue.id, A, None, "return").await?;
    // The source broker has no B thread rows, so this reads only the projected owner.
    let lookups = Lookups::open(&store).await?;
    assert!(
        !lookups
            .thread_candidates(B, &[&channel])
            .await?
            .contains(&issue.thread_id)
    );
    Ok(())
}

#[tokio::test]
async fn duplicate_projection_recovers_its_canonical_on_an_independent_return() -> Result<()> {
    const C: &str = "brd_01jd0000000000000000000052";
    let (first, second, third) = tokio::join!(
        common::Server::start(),
        common::Server::start(),
        common::Server::start()
    );
    let store = Store::open(first.jetstream().await).await?.with_board_routes([
        (B.to_owned(), second.jetstream().await),
        (C.to_owned(), third.jetstream().await),
    ])?;
    let who = owner();
    let all = Credentials(who.clone(), None);
    for board in [A, B, C] {
        store
            .for_board(board)
            .await?
            .mutate_board(board, &who, BoardAction::Create { name: board.into() })
            .await?;
    }
    let canonical = store.create_issue(A, &who, data("Canonical"), None).await?;
    let duplicate = store.create_issue(A, &who, data("Duplicate"), None).await?;
    store
        .change_scoped_relationship(
            A,
            &all,
            &duplicate.id,
            RelationshipAction::MarkDuplicate {
                canonical: canonical.id.clone(),
            },
        )
        .await?;
    store.transfer_issue(A, &all, &canonical.id, B, None, "move").await?;
    let moved = store.scoped_relationships(A, &all, &duplicate.id).await?;
    assert_eq!(moved.duplicate_of, Some(format!("{B}/{}", canonical.id)));
    store.transfer_issue(B, &all, &canonical.id, C, None, "onward").await?;
    store.transfer_issue(C, &all, &canonical.id, A, None, "return").await?;
    let restored = store.scoped_relationships(A, &all, &duplicate.id).await?;
    assert_eq!(restored.duplicate_of, Some(canonical.id));
    Ok(())
}
