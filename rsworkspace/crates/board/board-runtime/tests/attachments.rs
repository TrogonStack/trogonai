#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_runtime::attachments::{Attachment, DirectUploadError};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use tokio::{fs::File, io::AsyncWriteExt};
use trogon_decider::{EventEncode, EventType};
use trogonai_proto::board::{
    uploads::{UploadEventCase, v1 as uploads_v1},
    v1 as board_v1,
    v1::__buffa::oneof::principal::Kind as PrincipalKind,
};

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
    let server = common::Server::start_restartable().await;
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
    assert_eq!(saved.size, ATTACHMENT_LIMIT as u64);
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
    within_deadline(publish_and_expire()).await
}

async fn publish_and_expire() -> anyhow::Result<()> {
    let server = common::Server::start_restartable().await;
    let store = Store::open(server.jetstream().await).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;

    let started = store.start_attachment_upload(BOARD, &owner, None, None, 4).await?;
    assert_eq!(
        store
            .admit_attachment_upload(BOARD, &started.id, &started.key, &started.content_type)
            .await?
            .limit(),
        4
    );
    let expired = expiring_ticket(&server.jetstream().await, 0).await?;
    assert!(matches!(
        store
            .admit_attachment_upload(BOARD, &expired.id, &expired.key, &expired.content_type)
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
        .upload_attachment_payload(
            &store
                .admit_attachment_upload(BOARD, &pending.id, &pending.key, &pending.content_type)
                .await?,
            &mut file,
        )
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

/// Turns a hang into a failure, so a test reports the behaviour it waited on.
async fn within_deadline(test: impl std::future::Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(120), test)
        .await
        .map_err(|_| anyhow::anyhow!("test did not finish within its deadline"))?
}

const SEEDED_ID: &str = "seededticket0000000001";

/// Starts a pending upload whose ticket expires at `expires_at`, an expiry the public API never
/// issues, by appending its start event straight to the upload stream.
async fn expiring_ticket(
    js: &async_nats::jetstream::Context,
    expires_at: u64,
) -> anyhow::Result<board_runtime::attachments::DirectUpload> {
    let key = URL_SAFE_NO_PAD.encode([9; 32]);
    let event = uploads_v1::UploadEvent {
        event: Some(UploadEventCase::Started(Box::new(uploads_v1::UploadStarted {
            attachment: Attachment {
                id: SEEDED_ID.into(),
                name: "seeded.txt".into(),
                content_type: "text/plain".into(),
                size: 4,
                ..Default::default()
            }
            .into(),
            uploader: board_v1::Principal {
                kind: Some(PrincipalKind::Person(Box::new(board_v1::PrincipalId {
                    value: "owner".into(),
                }))),
            }
            .into(),
            proof: Sha256::digest(key.as_bytes()).to_vec(),
            expires_at,
        }))),
    };
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Trogon-Event-Type", event.event_type()?);
    headers.insert(
        "Nats-Msg-Id",
        trogon_std::NowV7::now_v7(&trogon_std::UuidV7Generator).to_string(),
    );
    js.publish_with_headers(
        format!("trogonai.board.v1.events.tenant.uploads.{BOARD}.{SEEDED_ID}"),
        headers,
        event.encode()?.into(),
    )
    .await?
    .await?;
    Ok(board_runtime::attachments::DirectUpload {
        id: SEEDED_ID.into(),
        content_type: "text/plain".into(),
        key,
        expires_at: String::new(),
    })
}

async fn upload_events(js: &async_nats::jetstream::Context, id: &str) -> anyhow::Result<usize> {
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let mut subjects = stream
        .info_with_subjects(format!("trogonai.board.v1.events.tenant.uploads.{BOARD}.{id}"))
        .await?;
    Ok(subjects.try_next().await?.map_or(0, |(_, count)| count))
}

async fn payload(bytes: &[u8]) -> anyhow::Result<File> {
    let mut file = File::from_std(tempfile::tempfile()?);
    file.write_all(bytes).await?;
    file.flush().await?;
    Ok(file)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_payloads_select_exactly_one_object() -> anyhow::Result<()> {
    within_deadline(race_payloads()).await
}

async fn race_payloads() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;
    for _ in 0..8 {
        let upload = store
            .start_attachment_upload(BOARD, &owner, Some("race.txt"), Some("text/plain"), 4)
            .await?;
        let (mut left, mut right) = (payload(b"left").await?, payload(b"rght").await?);
        let (left_store, right_store) = (store.clone(), store.clone());
        let (left_upload, right_upload) = (
            (upload.id.clone(), upload.key.clone(), upload.content_type.clone()),
            (upload.id.clone(), upload.key.clone(), upload.content_type.clone()),
        );
        let (left, right) = tokio::join!(
            tokio::spawn(async move {
                let (id, key, content_type) = left_upload;
                let admission = left_store
                    .admit_attachment_upload(BOARD, &id, &key, &content_type)
                    .await?;
                left_store.upload_attachment_payload(&admission, &mut left).await
            }),
            tokio::spawn(async move {
                let (id, key, content_type) = right_upload;
                let admission = right_store
                    .admit_attachment_upload(BOARD, &id, &key, &content_type)
                    .await?;
                right_store.upload_attachment_payload(&admission, &mut right).await
            }),
        );
        let outcomes = [left?, right?];
        let winners = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
        assert_eq!(winners, 1, "exactly one payload must be selected");
        assert!(outcomes.iter().any(|outcome| matches!(
            outcome.as_ref().map_err(|error| error.downcast_ref::<DirectUploadError>()),
            Err(Some(DirectUploadError::AlreadyUploaded))
        )));
        let finished = store.finish_attachment_upload(BOARD, &owner, &upload.id).await?;
        let (_, bytes) = store.download_attachment(BOARD, &owner, &upload.id).await?;
        assert!(bytes == b"left" || bytes == b"rght");
        assert_eq!(finished.id, upload.id);
        let blobs = js.get_object_store("board-attachment-blobs").await?;
        let prefix = format!("{BOARD}/direct/{}/", upload.id);
        let kept = blobs
            .list()
            .await?
            .try_filter(|info| std::future::ready(info.name.starts_with(&prefix) && !info.deleted))
            .try_collect::<Vec<_>>()
            .await?;
        assert_eq!(kept.len(), 1, "the losing payload must be discarded");
        assert_eq!(upload_events(&js, &upload.id).await?, 3);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_finishes_publish_the_upload_once() -> anyhow::Result<()> {
    within_deadline(race_finishes()).await
}

async fn race_finishes() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;
    for _ in 0..8 {
        let upload = store
            .start_attachment_upload(BOARD, &owner, Some("done.txt"), Some("text/plain"), 4)
            .await?;
        store
            .upload_attachment_payload(
                &store
                    .admit_attachment_upload(BOARD, &upload.id, &upload.key, &upload.content_type)
                    .await?,
                &mut payload(b"done").await?,
            )
            .await?;
        let finishes = (0..4).map(|_| {
            let (store, owner, id) = (store.clone(), owner.clone(), upload.id.clone());
            tokio::spawn(async move { store.finish_attachment_upload(BOARD, &owner, &id).await })
        });
        for finish in futures_util::future::join_all(finishes).await {
            assert_eq!(finish??.id, upload.id);
        }
        assert_eq!(upload_events(&js, &upload.id).await?, 3);
        assert_eq!(
            store.download_attachment(BOARD, &owner, &upload.id).await?.1,
            b"done".to_vec()
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_payload_admitted_before_its_ticket_expired_lands() -> anyhow::Result<()> {
    within_deadline(land_after_expiry()).await
}

async fn land_after_expiry() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = person("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Files".into() })
        .await?;
    let expires_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        + 2;
    let seeded = expiring_ticket(&js, expires_at).await?;
    let admission = store
        .admit_attachment_upload(BOARD, SEEDED_ID, &seeded.key, "text/plain")
        .await?;
    // The body was still streaming when the ticket expired.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    // A request that arrives now is refused, while the admitted one still lands.
    assert!(matches!(
        store
            .admit_attachment_upload(BOARD, SEEDED_ID, &seeded.key, "text/plain")
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(DirectUploadError::Missing),
    ));
    store
        .upload_attachment_payload(&admission, &mut payload(b"late").await?)
        .await?;
    let finished = store.finish_attachment_upload(BOARD, &owner, SEEDED_ID).await?;
    assert_eq!(
        store.download_attachment(BOARD, &owner, SEEDED_ID).await?,
        (finished, b"late".to_vec())
    );
    Ok(())
}
