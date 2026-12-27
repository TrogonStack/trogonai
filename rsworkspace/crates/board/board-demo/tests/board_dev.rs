#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! `board-dev` end to end: the real binary on a real JetStream server.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result};
use board_client::trogonai::board::v1alpha1 as api;
use board_runtime::test_support as common;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

fn board_dev(nats: &str, listen: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_board-dev"));
    command
        .args(["--nats-url", nats, "--listen", listen])
        .env_remove("BOARD_DEV_TOKEN")
        .env_remove("BOARD_TENANT")
        .env_remove("BOARD_OIDC_ISSUER")
        .env_remove("BOARD_SPICEDB_ENDPOINT")
        .env_remove("BOARD_NATS_CREDS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn free_loopback_port() -> Result<u16> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    Ok(listener.local_addr()?.port())
}

/// Wait for `child` to fail and return what it wrote to stderr.
async fn failure(mut child: Child) -> Result<String> {
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .context("board-dev kept running")??;
    assert!(!status.success());
    let mut lines = BufReader::new(child.stderr.take().context("stderr")?).lines();
    let mut text = String::new();
    while let Some(line) = lines.next_line().await? {
        text.push_str(&line);
        text.push('\n');
    }
    Ok(text)
}

#[tokio::test]
async fn serves_one_token_over_jetstream_and_creates_a_board() -> Result<()> {
    let broker = common::Server::start_dedicated().await;
    let nats = format!("nats://{}", broker.address());
    let port = free_loopback_port().await?;
    let mut child = board_dev(&nats, &format!("127.0.0.1:{port}"))
        .args(["--create-board", "Dev board"])
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().context("stdout")?).lines();
    let mut settings = std::collections::BTreeMap::new();
    for _ in 0..3 {
        let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line())
            .await
            .context("board-dev printed no settings")??;
        let Some(line) = line else {
            anyhow::bail!("board-dev stopped: {}", failure(child).await?);
        };
        let (name, value) = line.split_once('=').context("a NAME=value line")?;
        settings.insert(name.to_owned(), value.to_owned());
    }
    assert_eq!(settings["BOARD_ENDPOINT"], format!("http://127.0.0.1:{port}"));
    let board = &settings["BOARD_ID"];
    assert!(board_runtime::board_id(board).is_ok(), "{board}");

    let client = board_client::connect(
        &settings["BOARD_ENDPOINT"],
        connectrpc::Protocol::Connect,
        Some(&settings["BOARD_TOKEN"]),
        None,
    )?;
    let created = client
        .get_board(api::GetBoardRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(created.name, "Dev board");

    let agent = board_client::connect(
        &settings["BOARD_ENDPOINT"],
        connectrpc::Protocol::Connect,
        Some(&settings["BOARD_TOKEN"]),
        Some("scout"),
    )?;
    let seen = agent
        .get_board(api::GetBoardRequest {
            board_id: board.clone(),
            include_activity: Some(true),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(seen.viewer_actor, "operator+scout");

    let stranger = board_client::connect(
        &settings["BOARD_ENDPOINT"],
        connectrpc::Protocol::Connect,
        Some("not-the-token-at-all"),
        None,
    )?;
    let refused = stranger
        .get_board(api::GetBoardRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await;
    assert!(refused.is_err());
    Ok(())
}

#[tokio::test]
async fn refuses_to_listen_beyond_loopback() -> Result<()> {
    let error = failure(board_dev("nats://127.0.0.1:1", "0.0.0.0:0").spawn()?).await?;
    assert!(error.contains("loopback only"), "{error}");
    Ok(())
}

#[tokio::test]
async fn refuses_a_nats_server_beyond_loopback() -> Result<()> {
    let error = failure(board_dev("nats://nats.example.com:4222", "127.0.0.1:0").spawn()?).await?;
    assert!(error.contains("loopback only"), "{error}");
    Ok(())
}

#[tokio::test]
async fn refuses_a_production_gateways_environment() -> Result<()> {
    let error = failure(
        board_dev("nats://127.0.0.1:1", "127.0.0.1:0")
            .env("BOARD_OIDC_ISSUER", "https://issuer.example.com")
            .spawn()?,
    )
    .await?;
    assert!(error.contains("BOARD_OIDC_ISSUER"), "{error}");
    Ok(())
}
