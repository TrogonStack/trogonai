use std::collections::BTreeSet;
use std::io::Cursor;

use async_nats::jetstream::object_store::ObjectMetadata;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use trogonai_board_threads_proto::threads::v1::Attachment;

use super::{generate_id, principal_to_proto, valid_attachment_id};
use crate::Store;
use crate::access::Caller;
use crate::test_support::Server;

const BOARD: &str = "brd_01jd0000000000000000000a01";
const OTHER_BOARD: &str = "brd_01jd0000000000000000000a02";

#[test]
fn attachment_resource_ids_require_the_prefix_and_canonical_uuid() -> anyhow::Result<()> {
    let id = generate_id()?;
    let suffix = id.strip_prefix("att_").unwrap();
    assert_eq!(uuid::Uuid::try_parse(suffix)?.get_version_num(), 4);
    assert!(valid_attachment_id(&id));
    assert!(!valid_attachment_id(suffix));
    assert!(!valid_attachment_id(&format!("msg_{suffix}")));
    assert!(!valid_attachment_id(&id.replace('-', "")));
    assert!(!valid_attachment_id("att_"));
    assert!(!valid_attachment_id("AAAAAAAAAAAAAAAAAAAAAA"));
    assert!(!valid_attachment_id("att_AAAAAAAAAAAAAAAAAAAAAA"));
    Ok(())
}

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
    let id = &generate_id()?;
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
    let id = &generate_id()?;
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
