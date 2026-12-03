#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use std::collections::BTreeSet;

use board_domain::board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal};
use board_runtime::{
    Store,
    access::{AccessError, Caller},
    attachments::{ATTACHMENT_LIMIT, AttachmentError},
};

const BOARD: &str = "brd-01jd0000000000000000000000";
const OTHER: &str = "brd-01jd0000000000000000000001";

fn person(id: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Post, Permission::Manage]),
            delegated_cap: None,
        },
        can_create_board: true,
        credential_until: None,
        profile: None,
        profile_details: None,
    }
}

async fn grant(store: &Store, owner: &Caller, target: &Caller, pattern: &str) -> anyhow::Result<()> {
    store
        .mutate_board(
            BOARD,
            owner,
            BoardAction::Grant(Grant {
                id: if pattern == "*" { "reader-all" } else { "reader-channel" }.into(),
                grantee: Grantee::Individual(target.access.principal.clone()),
                pattern: pattern.to_owned().try_into()?,
                permissions: BTreeSet::from([Permission::Read]),
            }),
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn only_admitted_uploaders_and_unrestricted_readers_can_fetch_unattached_bytes() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let owner = person("owner");
    let reader = person("reader");
    for board in [BOARD, OTHER] {
        store
            .mutate_board(board, &owner, BoardAction::Create { name: "Files".into() })
            .await?;
    }
    grant(&store, &owner, &reader, "ops").await?;
    assert!(matches!(
        store
            .upload_attachment(BOARD, &reader, Some("file"), None, b"abc")
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AccessError::Denied),
    ));

    let bytes = vec![0x8f; ATTACHMENT_LIMIT];
    let saved = store
        .upload_attachment(
            BOARD,
            &owner,
            Some("screens/after fix.png"),
            Some("Image/PNG; x=y"),
            &bytes,
        )
        .await?;
    assert_eq!(saved.name, "after fix.png");
    assert_eq!(saved.content_type, "image/png");
    assert_eq!(saved.size, ATTACHMENT_LIMIT);
    assert!(saved.id.len() == 22 && !saved.id.starts_with('-'));
    assert!(
        saved
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    );
    assert!(matches!(
        store
            .download_attachment(BOARD, &reader, &saved.id)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AttachmentError::Missing),
    ));
    assert!(matches!(
        store
            .download_attachment(OTHER, &owner, &saved.id)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AttachmentError::Missing),
    ));
    let mut profile = owner.clone();
    profile.profile = Some("uploader".into());
    assert_eq!(
        store.download_attachment(BOARD, &profile, &saved.id).await?,
        (saved.clone(), bytes.clone())
    );

    grant(&store, &owner, &reader, "*").await?;
    let server = server.restart().await;
    let reopened = Store::open(server.jetstream().await).await?;
    assert_eq!(
        reopened.download_attachment(BOARD, &reader, &saved.id).await?,
        (saved.clone(), bytes)
    );

    reopened
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::Revoke {
                grant_id: "reader-all".into(),
            },
        )
        .await?;
    assert!(matches!(
        reopened
            .download_attachment(BOARD, &reader, &saved.id)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AttachmentError::Missing),
    ));
    Ok(())
}

#[tokio::test]
async fn refuses_unsafe_names_and_out_of_bounds_bytes() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;

    for (name, expected) in [
        ("dir/.env", "attachment names can't start with a dot"),
        (
            "invoice\u{202e}fdp.exe",
            "attachment names can't hold invisible formatting characters",
        ),
        (
            "shot\u{200b}.png",
            "attachment names can't hold invisible formatting characters",
        ),
        (
            "two\u{2029}lines",
            "attachment names can't hold invisible formatting characters",
        ),
    ] {
        let failure = store
            .upload_attachment(BOARD, &owner, Some(name), None, b"abc")
            .await
            .unwrap_err();
        assert_eq!(failure.to_string(), expected);
    }
    for (data, expected) in [
        (Vec::new(), "the file is empty"),
        (vec![0; ATTACHMENT_LIMIT + 1], "attachments are at most 4 MB"),
    ] {
        let failure = store
            .upload_attachment(BOARD, &owner, None, None, &data)
            .await
            .unwrap_err();
        assert_eq!(failure.to_string(), expected);
    }
    Ok(())
}

#[tokio::test]
async fn direct_upload_publication_survives_restart_and_capabilities_expire() -> anyhow::Result<()> {
    use board_runtime::attachments::DirectUploadError;
    use tokio::{fs::File, io::AsyncWriteExt};

    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;

    let expired = store.start_attachment_upload(BOARD, &owner, None, None, 4).await?;
    assert_eq!(
        store
            .attachment_upload_limit(BOARD, &expired.id, &expired.key, &expired.content_type)
            .await?,
        4
    );
    let bucket = server
        .jetstream()
        .await
        .get_key_value("board-attachment-uploads")
        .await?;
    let key = format!("{BOARD}.{}", expired.id);
    let current = bucket.entry(&key).await?.unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&current.value)?;
    state["expires_at"] = serde_json::json!(0);
    bucket
        .update(&key, serde_json::to_vec(&state)?.into(), current.revision)
        .await?;
    assert!(matches!(
        store
            .attachment_upload_limit(BOARD, &expired.id, &expired.key, &expired.content_type)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(DirectUploadError::Missing),
    ));

    let pending = store
        .start_attachment_upload(BOARD, &owner, Some("report.txt"), Some("text/plain"), 4)
        .await?;
    let mut file = File::from_std(tempfile::tempfile()?);
    file.write_all(b"test").await?;
    file.flush().await?;
    store
        .upload_attachment_payload(BOARD, &pending.id, &pending.key, &pending.content_type, &mut file)
        .await?;

    let server = server.restart().await;
    let reopened = Store::open(server.jetstream().await).await?;
    assert!(matches!(
        reopened
            .download_attachment(BOARD, &owner, &pending.id)
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(AttachmentError::Missing),
    ));
    let finished = reopened.finish_attachment_upload(BOARD, &owner, &pending.id).await?;
    assert_eq!(
        reopened.download_attachment(BOARD, &owner, &pending.id).await?,
        (finished, b"test".to_vec())
    );
    Ok(())
}
