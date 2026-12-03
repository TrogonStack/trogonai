use super::{api, vercel_schemas_tests::Fixture};
use anyhow::{Context, ensure};
use api::mutate_board_request::Action;
use std::path::PathBuf;
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to an installed @vercel/board package"]
async fn stock_vercel_sdk_exchanges_slack_posts_and_delivery_receipts() -> anyhow::Result<()> {
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE to the installed @vercel/board directory")?,
    )
    .canonicalize()?;
    let fixture = Fixture::start().await?;
    let channel = "support/slack";
    let key = "slack-sdk-fixture";
    fixture.mutate(Action::CreateChannel(channel.into())).await?;
    for (id, target, permissions) in [
        (
            "slack-sdk-owner",
            api::grantee::Target::Person("owner".into()),
            vec![
                api::Permission::Read,
                api::Permission::Post,
                api::Permission::Label,
                api::Permission::Manage,
            ],
        ),
        (
            "slack-sdk-workload",
            api::grantee::Target::Workload("machine".into()),
            vec![api::Permission::Read, api::Permission::Post],
        ),
    ] {
        fixture
            .mutate(Action::Grant(Box::new(api::Grant {
                id: id.into(),
                pattern: channel.into(),
                grantee: buffa::MessageField::some(api::Grantee {
                    target: Some(target),
                    ..Default::default()
                }),
                permissions: permissions.into_iter().map(Into::into).collect(),
                ..Default::default()
            })))
            .await?;
    }
    fixture
        .mutate(Action::SetConnectorSync(Box::new(api::SetConnectorSync {
            channel: channel.into(),
            workload_id: "machine".into(),
            key: key.into(),
            enabled: true,
            ..Default::default()
        })))
        .await?;

    let mount = fixture.mount.clone();
    let auth = fixture.auth.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new("node")
            .args(["--input-type=module", "--eval", include_str!("slack_sdk.mjs")])
            .arg(package)
            .args([channel, key])
            .env("BOARD_URL", mount)
            .env("BOARD_TOKEN", auth.machine_credential())
            .env("BOARD_TEST_WRITER_TOKEN", &auth.owner)
            .output()
    })
    .await??;
    ensure!(
        output.status.success(),
        "stock Vercel SDK Slack transport failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
            .replace(&fixture.auth.machine_credential(), "[credential]")
            .replace(&fixture.auth.owner, "[credential]"),
    );
    Ok(())
}
