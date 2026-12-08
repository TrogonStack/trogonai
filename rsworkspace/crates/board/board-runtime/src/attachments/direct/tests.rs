//! Legacy upload import races. The import hook is process wide, so these tests hold one key each.

use std::time::Duration;

use anyhow::{Result, anyhow};
use async_nats::jetstream::{self, kv};
use board_domain::{
    attachment_upload::{UploadStage, UploadState},
    board::Principal,
};
use futures_util::TryStreamExt;
use serde_json::json;
use trogonai_proto::board::uploads::v1;

use super::{Attachment, import_test_hook};
use crate::{Store, constants::LEGACY_UPLOADS_BUCKET, test_support::Server};

const BOARD: &str = "brd-01jd00000000000000000000b1";
const ID: &str = "legacyticket0000000002";
const OBJECT: &str = "brd-01jd00000000000000000000b1/direct/legacyticket0000000002/object";
/// How long the test waits on the held import before it reports a failure instead of hanging.
const DEADLINE: Duration = Duration::from_secs(30);

/// Clears the import hook when the test ends, even when it fails.
struct Installed;

impl Drop for Installed {
    fn drop(&mut self) {
        import_test_hook::set(None);
    }
}

fn legacy(state: serde_json::Value) -> Result<Vec<u8>> {
    let attachment = Attachment {
        id: ID.into(),
        name: "legacy.txt".into(),
        content_type: "text/plain".into(),
        size: 4,
    };
    let uploader = Principal::Person("ada".to_owned().try_into()?);
    let proof = [7_u8; 32];
    Ok(serde_json::to_vec(&json!({
        "attachment": attachment,
        "uploader": uploader,
        "proof": proof,
        "expires_at": 1,
        "state": state,
    }))?)
}

async fn events(js: &jetstream::Context, key: &str) -> Result<usize> {
    let stream = js.get_stream("BOARD_EVENTS").await?;
    let mut subjects = stream
        .info_with_subjects(format!("trogonai.board.v1.events.tenant.uploads.{key}"))
        .await?;
    Ok(subjects.try_next().await?.map_or(0, |(_, count)| count))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_legacy_ticket_finished_during_its_import_is_imported_as_finished() -> Result<()> {
    let server = Server::start().await;
    let js = server.jetstream().await;
    let store = Box::pin(Store::open(js.clone())).await?;
    let key = format!("{BOARD}.{ID}");
    let bucket = js
        .create_key_value(kv::Config {
            bucket: LEGACY_UPLOADS_BUCKET.into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    bucket.put(&key, legacy(json!("Pending"))?.into()).await?;

    let hook = import_test_hook::Hook::new(&key);
    import_test_hook::set(Some(hook.clone()));
    let _installed = Installed;
    let reader = tokio::spawn({
        let store = store.clone();
        async move { store.finished_attachment_key(BOARD, ID).await }
    });
    // The reader has seen a pending ticket; the legacy writer finishes it before the import lands.
    if tokio::time::timeout(DEADLINE, hook.reached()).await.is_err() {
        reader.abort();
        return Err(anyhow!("the import never read the legacy ticket: {:?}", reader.await));
    }
    bucket.put(&key, legacy(json!({ "Finished": OBJECT }))?.into()).await?;
    tokio::time::timeout(DEADLINE, hook.resume())
        .await
        .map_err(|_| anyhow!("the held import never resumed"))?;

    let finished = tokio::time::timeout(DEADLINE, reader)
        .await
        .map_err(|_| anyhow!("the import never finished"))???;
    assert_eq!(finished.as_deref(), Some(OBJECT));
    let state: UploadState = store.uploads.state::<UploadState, v1::UploadEvent>(&key).await?;
    assert_eq!(state.stage(), Some(&UploadStage::Finished(OBJECT.into())));
    assert!(state.imported());
    // Started from the first import, then selected and finished from the catch-up.
    assert_eq!(events(&js, &key).await?, 3);
    Ok(())
}
