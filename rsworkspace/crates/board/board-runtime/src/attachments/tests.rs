use std::collections::BTreeSet;
use std::io::Cursor;

use async_nats::jetstream::object_store::ObjectMetadata;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use trogonai_proto::board::threads::v1::Attachment;

use super::principal_to_proto;
use crate::Store;
use crate::access::Caller;
use crate::test_support::Server;

const BOARD: &str = "brd-01jd0000000000000000000a01";
const OTHER_BOARD: &str = "brd-01jd0000000000000000000a02";

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
    }
}

async fn seed(store: &Store, board: &str, id: &str, record: &str, bytes: &[u8]) -> anyhow::Result<()> {
    let key = format!("{board}/{id}");
    store
        .attachment_blobs()
        .await?
        .put(
            ObjectMetadata {
                name: key,
                description: Some(record.to_owned()),
                ..Default::default()
            },
            &mut Cursor::new(bytes),
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn prior_wrapped_records_keep_their_uploader_for_reads_and_copies() -> anyhow::Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = caller();
    for board in [BOARD, OTHER_BOARD] {
        store
            .mutate_board(board, &who, BoardAction::Create { name: "Files".into() })
            .await?;
    }
    let id = "AAAAAAAAAAAAAAAAAAAAAA";
    // This is the object description written before the uploader moved into
    // `Attachment`. Keep it independent of the current decoder types.
    let record = serde_json::to_string(&serde_json::json!({
        "attachment": {
            "id": id,
            "name": "old.txt",
            "content_type": "text/plain",
            "size": 3,
        },
        "uploader": who.access.principal,
    }))?;
    seed(&store, BOARD, id, &record, b"old").await?;

    let (attachment, bytes) = store.download_attachment(BOARD, &who, id).await?;
    assert_eq!(bytes, b"old");
    assert_eq!(
        attachment.uploader.as_option(),
        Some(&principal_to_proto(&who.access.principal))
    );

    assert!(
        store
            .copy_attachment_for_transfer(&store, BOARD, OTHER_BOARD, id)
            .await?
    );
    let (copied, bytes) = store.download_attachment(OTHER_BOARD, &who, id).await?;
    assert_eq!(bytes, b"old");
    assert_eq!(
        copied.uploader.as_option(),
        Some(&principal_to_proto(&who.access.principal))
    );
    Ok(())
}

#[tokio::test]
async fn bare_records_remain_readable_during_a_mixed_version_rollout() -> anyhow::Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let who = caller();
    store
        .mutate_board(BOARD, &who, BoardAction::Create { name: "Files".into() })
        .await?;
    let id = "BBBBBBBBBBBBBBBBBBBBBB";
    let bare = Attachment {
        id: id.into(),
        name: "bare.txt".into(),
        content_type: "text/plain".into(),
        size: 4,
        uploader: principal_to_proto(&who.access.principal).into(),
        ..Default::default()
    };
    seed(&store, BOARD, id, &serde_json::to_string(&bare)?, b"bare").await?;

    let (attachment, bytes) = store.download_attachment(BOARD, &who, id).await?;
    assert_eq!(bytes, b"bare");
    assert_eq!(attachment.uploader, bare.uploader);
    Ok(())
}
