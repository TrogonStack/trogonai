use anyhow::Context;
use reqwest::StatusCode;
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::{CHANNEL, Connector, KEY, author};

#[tokio::test]
async fn generic_http_intake_keeps_the_live_source_lease_on_callback_writes() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let source = format!("{KEY}:opaque-room");
    let external_thread = format!("{KEY}:opaque-thread");
    connector.mutate(json!({"setConnectorSource":{"bind":{"channel":CHANNEL,"workloadId":"machine","key":KEY,"externalChannel":source}}})).await?;
    connector.http.post(format!("{}/inbox/{KEY}",connector.fixture.mount)).bearer_auth(&connector.token)
        .json(&json!({"events":[{"id":"generic-intake-event","raw":null,"event":{"kind":"message","channel":source,"thread":external_thread,"subthread":null,"message":"root/one","isRoot":true,"text":"external root","context":null,"author":author("author-person","External author")}}]}))
        .send().await?.error_for_status()?;
    let page = connector.read(&format!("/inbox/{KEY}/next")).await?;
    let item = page["items"]
        .as_array()
        .and_then(|items| items.first())
        .context("leased inbox event")?;
    let id = item["id"].as_str().context("inbox id")?;
    let lease = item["lease"].as_str().context("inbox lease")?;
    let input = json!({"op":"post","channel":CHANNEL,"from":KEY,"id":"generic-live-import","text":"external root","noSync":false,"author":author("author-person","External author"),"origin":{"channel":source,"thread":external_thread,"message":"root/one","subthread":null,"context":null}});
    let send = async |body: &Value| {
        connector
            .import(body)
            .header("x-board-inbox-id", id)
            .header("x-board-inbox-lease", lease)
            .send()
            .await
    };
    let first = send(&input).await?;
    let status = first.status();
    let first: Value = first.json().await?;
    assert_eq!(status, StatusCode::OK, "valid live generic import: {first}");
    let root = first["message"].as_str().context("imported root")?;
    let callback = json!({"op":"post","channel":CHANNEL,"re":root,"from":null,"origin":null,"text":"callback reply","author":author("callback-person","Callback")});
    assert_eq!(send(&callback).await?.status(), StatusCode::OK);
    let mut wrong = callback.clone();
    wrong["origin"] = json!({"channel":source,"thread":format!("{KEY}:wrong-thread"),"message":"wrong/root","subthread":null,"context":null});
    assert_eq!(send(&wrong).await?.status(), StatusCode::FORBIDDEN);
    connector
        .http
        .post(format!("{}/inbox/{KEY}/{id}/ack", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .json(&json!({"lease":lease}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(send(&callback).await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(send(&input).await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_sdk_lifecycle_and_callback_writes_keep_native_intake_authority() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "another-provider")
        .send()
        .await?
        .error_for_status()?;
    let source = format!("{KEY}:opaque-lifecycle-room");
    let external_thread = format!("{KEY}:opaque-lifecycle-thread");
    connector.mutate(json!({"setConnectorSource":{"bind":{"channel":CHANNEL,"workloadId":"machine","key":KEY,"externalChannel":source}}})).await?;
    connector.http.post(format!("{}/inbox/{KEY}",connector.fixture.mount)).bearer_auth(&connector.token)
        .json(&json!({"events":[{"id":"generic-lifecycle-event","raw":{"marker":"generic-lifecycle"},"event":{"kind":"lifecycle","channel":source,"thread":external_thread,"type":"opened","title":"Native lifecycle root","url":null,"body":"Lifecycle body","labels":{"state":"open"},"unset":[],"reply":null,"createRoot":true,"author":author("author-person","External author")}}]}))
        .send().await?.error_for_status()?;
    let hosting = std::path::PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_HOSTING_PACKAGE")
            .context("set BOARD_TEST_HOSTING_PACKAGE")?,
    )
    .canonicalize()?;
    let package = std::path::PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE")?,
    )
    .canonicalize()?;
    let mount = connector.fixture.mount.clone();
    let token = connector.token.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .arg("--experimental-transform-types")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/sdk/generic_sync_intake.mjs"
            ))
            .arg(hosting)
            .arg(package)
            .arg(mount)
            .arg(CHANNEL)
            .arg(KEY)
            .env("BOARD_GENERIC_SYNC_TOKEN", token)
            .output()
    })
    .await??;
    anyhow::ensure!(
        output.status.success(),
        "stock lifecycle callback failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["callbacks"], 1);
    assert_eq!(report["detachedDenied"], true);
    assert_eq!(report["remaining"], 0);
    assert!(report["root"].is_string());
    let found = connector.read(&format!("/sync/find?thread={external_thread}")).await?;
    assert_eq!(found["message"], Value::Null);
    assert_eq!(found["thread"], report["root"]);
    Ok(())
}
