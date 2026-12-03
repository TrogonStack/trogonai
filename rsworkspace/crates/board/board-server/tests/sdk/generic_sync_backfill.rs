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
