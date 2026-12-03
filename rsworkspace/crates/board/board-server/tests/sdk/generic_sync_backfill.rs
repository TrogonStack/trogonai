use anyhow::Context;
use serde_json::Value;
use trogon_std::env::{ReadEnv, SystemEnv};

use super::{CHANNEL, Connector, KEY};

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_sdk_backfills_a_new_target_and_preserves_no_sync_delivery_suppression() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "backfill-provider")
        .send()
        .await?
        .error_for_status()?;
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
                "/tests/sdk/generic_sync_backfill.mjs"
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
        "stock target backfill failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["delivered"], 2);
    assert_eq!(report["backfillEvents"], 1);
    assert_eq!(report["silentDelivered"], 0);
    assert_eq!(report["remaining"], 0);
    Ok(())
}

#[tokio::test]
async fn registered_slack_connectors_can_apply_rich_operations_to_legacy_imports() -> anyhow::Result<()> {
    let connector = Connector::start().await?;
    connector
        .register(&connector.token, KEY, "slack")
        .send()
        .await?
        .error_for_status()?;
    let source = format!("{KEY}:C0123ABC");
    let thread = format!("{source}:1730000000.000001");
    let author = serde_json::json!({"id":format!("{KEY}:user:U0123ABC"),"handle":"author","name":"Slack author","avatar":null,"isBot":false});
    let root = connector.import(&serde_json::json!({
        "op":"post","from":KEY,"channel":CHANNEL,"id":"legacy-slack-rich-root","text":"Existing Slack root","noSync":false,
        "author":author,"source":{"key":KEY,"channel":source,"thread":thread},
        "origin":{"channel":source,"thread":thread,"message":"1730000000.000001","subthread":null,"context":null}
    })).send().await?;
    let status = root.status();
    let root: Value = root.json().await?;
    assert_eq!(status, reqwest::StatusCode::OK, "valid legacy Slack root: {root}");
    connector.http.post(format!("{}/inbox/{KEY}", connector.fixture.mount)).bearer_auth(&connector.token)
        .json(&serde_json::json!({"events":[{"id":"legacy-slack-rich-reaction","raw":null,"event":{"kind":"reaction","channel":source,"thread":thread,"subthread":null,"message":"1730000000.000001","emoji":"thumbsup","added":true,"author":author}}]}))
        .send().await?.error_for_status()?;
    let pending = connector.read(&format!("/inbox/{KEY}/next")).await?;
    let item = pending["items"]
        .as_array()
        .and_then(|items| items.first())
        .context("leased Slack reaction")?;
    let inbox_id = item["id"].as_str().context("inbox id")?;
    let lease = item["lease"].as_str().context("inbox lease")?;
    let reaction = serde_json::json!({"op":"react","from":KEY,"author":author,"origin":{"thread":thread,"message":"1730000000.000001"},"emoji":"thumbsup","remove":false});
    assert_eq!(
        connector
            .import(&reaction)
            .header("x-board-inbox-id", inbox_id)
            .header("x-board-inbox-lease", "wrong-lease")
            .send()
            .await?
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    connector
        .import(&reaction)
        .header("x-board-inbox-id", inbox_id)
        .header("x-board-inbox-lease", lease)
        .send()
        .await?
        .error_for_status()?;
    connector
        .http
        .post(format!("{}/inbox/{KEY}/{inbox_id}/ack", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .json(&serde_json::json!({"lease":lease}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        connector
            .import(&reaction)
            .header("x-board-inbox-id", inbox_id)
            .header("x-board-inbox-lease", lease)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let mut outcomes = Vec::new();
    for mut body in [
        serde_json::json!({"op":"react","emoji":"thumbsup","remove":false}),
        serde_json::json!({"op":"labels","set":{"provider":"rich"},"unset":[],"if":{}}),
        serde_json::json!({"op":"links","links":[{"url":"https://example.invalid/slack","message":null,"snapshot":null,"unavailable":null}]}),
        serde_json::json!({"op":"delete"}),
    ] {
        body["from"] = serde_json::json!(KEY);
        body["author"] = author.clone();
        body["origin"] = serde_json::json!({"thread":thread,"message":"1730000000.000001"});
        let changed = connector.import(&body).send().await?;
        let status = changed.status();
        let changed: Value = changed.json().await?;
        if status == reqwest::StatusCode::OK {
            assert_eq!(changed["message"], root["message"]);
        }
        outcomes.push((body["op"].as_str().unwrap().to_owned(), status.as_u16(), changed));
    }
    assert!(
        outcomes.iter().all(|(_, status, _)| *status == 200),
        "registered Slack mutation outcomes: {outcomes:?}"
    );
    connector.opt_in(false).await?;
    assert_eq!(
        connector.import(&reaction).send().await?.status(),
        reqwest::StatusCode::FORBIDDEN
    );
    Ok(())
}
