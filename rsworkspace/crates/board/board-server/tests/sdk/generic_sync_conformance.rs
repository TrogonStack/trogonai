use std::path::PathBuf;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::{CHANNEL, Connector};

async fn reconcile(queue: &board_runtime::tasks::TaskQueue<'_>, board: &str) -> anyhow::Result<()> {
    let mut clock = tokio::time::interval(std::time::Duration::from_secs(1));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        clock.tick().await;
        queue.tick(board).await?;
    }
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_VERCEL_PACKAGE pointing to the pinned stock SDK"]
async fn stock_workload_report_exercises_every_generic_sync_case() -> anyhow::Result<()> {
    run_report(false).await
}

#[tokio::test]
#[ignore = "requires BOARD_TEST_HOSTING_PACKAGE and BOARD_TEST_VERCEL_PACKAGE"]
async fn stock_mounted_workload_report_exercises_every_generic_sync_case() -> anyhow::Result<()> {
    run_report(true).await
}

async fn run_report(mounted: bool) -> anyhow::Result<()> {
    let principal = if mounted {
        "vercel:project:prj_mountedconformance:production"
    } else {
        "machine"
    };
    let connector = if mounted {
        Connector::start_with_bindings(board_server::VercelBindings {
            projects: vec![board_server::VercelProjectBinding {
                project_id: "prj_mountedconformance".into(),
                name: None,
                environment: "production".into(),
                workload_id: "machine".into(),
            }],
            ..Default::default()
        })
        .await?
    } else {
        Connector::start().await?
    };
    connector
        .mutate(json!({"grant":{
            "id":"conformance-worker","pattern":CHANNEL,"grantee":{"workload":"machine"},
            "permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_REACT","PERMISSION_LABEL","PERMISSION_MANAGE"]
        }}))
        .await?;
    connector
        .mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":"conformance","enabled":true
        }}))
        .await?;
    let package = PathBuf::from(
        SystemEnv
            .var_os("BOARD_TEST_VERCEL_PACKAGE")
            .context("set BOARD_TEST_VERCEL_PACKAGE")?,
    )
    .canonicalize()?;
    let mount = connector.fixture.mount.clone();
    let mutate = connector.mutate_url.clone();
    let token = connector.token.clone();
    let manager = connector.fixture.auth.owner.clone();
    let queue = board_runtime::tasks::TaskQueue::open(&connector.fixture.store).await?;
    let reconciliation = reconcile(&queue, &connector.fixture.board);
    let process = tokio::task::spawn_blocking(move || {
        let mut command = std::process::Command::new("node");
        if mounted {
            command.arg("--experimental-transform-types");
        }
        command
            .arg(if mounted {
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/sdk/generic_sync_mounted_conformance.mjs"
                )
            } else {
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/sdk/generic_sync_conformance.mjs")
            })
            .arg(package)
            .args([&mount, CHANNEL, &mutate, principal]);
        if mounted {
            command.arg(
                SystemEnv
                    .var_os("BOARD_TEST_HOSTING_PACKAGE")
                    .context("set BOARD_TEST_HOSTING_PACKAGE")?,
            );
        }
        command
            .env("BOARD_TOKEN", token)
            .env("BOARD_MANAGER_TOKEN", manager)
            .output()
            .map_err(anyhow::Error::from)
    });
    let output = tokio::select! {
        output = process => output??,
        result = reconciliation => { result?; anyhow::bail!("task reconciliation stopped") },
    };
    let mut report: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "the stock workload report was unavailable: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    connector
        .register(&connector.token, "conformance", "conformance")
        .send()
        .await?
        .error_for_status()?;
    let foreign_owner = connector
        .register(
            &connector.fixture.auth.project_credential("preview"),
            "conformance",
            "conformance",
        )
        .send()
        .await?
        .status();
    let foreign_key = connector
        .http
        .get(format!("{}/inbox/unapproved-key/next", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .send()
        .await?
        .status();
    connector
        .mutate(json!({"setConnectorSync":{
            "channel":CHANNEL,"workloadId":"machine","key":"conformance","enabled":false
        }}))
        .await?;
    let opted_out = connector
        .http
        .get(format!("{}/inbox/conformance/next", connector.fixture.mount))
        .bearer_auth(&connector.token)
        .send()
        .await?
        .status();
    report["controls"] =
        json!({"foreignOwner":foreign_owner.as_u16(),"foreignKey":foreign_key.as_u16(),"optedOut":opted_out.as_u16()});
    println!("{}", serde_json::to_string_pretty(&report)?);
    if mounted {
        ensure!(
            report["report"]["ok"] == true,
            "the full mounted stock contract is incomplete"
        );
        ensure!(
            report["mountedChecks"]
                .as_object()
                .is_some_and(|checks| checks.len() == 5 && checks.values().all(|value| value == true)),
            "the mounted provider link and native admission checks are incomplete"
        );
    }
    ensure!(
        [foreign_owner, foreign_key, opted_out]
            .into_iter()
            .all(|status| status == reqwest::StatusCode::FORBIDDEN),
        "fixture provisioning must preserve connector authority refusals"
    );
    ensure!(
        report["identity"]["principal"] == principal,
        "the report must use its own verified workload"
    );
    let checks = report["report"]["checks"].as_array().context("full stock checks")?;
    ensure!(checks.len() > 80, "the full unchanged corpus must run");
    let sync: Vec<_> = checks.iter().filter(|check| check["group"] == "sync").collect();
    ensure!(sync.len() == 7, "every stock sync check must be retained");
    ensure!(
        sync.iter().all(|check| check["status"] == "passed"),
        "the generic sync contract is incomplete"
    );
    Ok(())
}
