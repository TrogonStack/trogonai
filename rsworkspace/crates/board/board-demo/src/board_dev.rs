// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
//! `board-dev`: a Board gateway for local development, with one static token.
//!
//! It serves the same gateway and JetStream store as `board-server` on a
//! loopback port over a loopback NATS server, and accepts one bearer token
//! that grants the operator role. It prints the settings `board-mcp` and the
//! `board` CLI need. Development only: see [`board_demo::dev`].

use std::net::SocketAddr;
use std::process::ExitCode;

use anyhow::{Context, Result};
use board_demo::board::serve_on;
use board_demo::dev::{
    ensure_loopback_listen, ensure_loopback_nats, ensure_not_production, new_board_id, token_or_generate,
};
use clap::Parser;
use trogon_std::env::SystemEnv;

#[derive(Parser)]
#[command(
    about = "Serve a Board gateway for local development with one static token. Never for a deployment: it grants \
             the operator role to whoever holds the token."
)]
struct Args {
    /// NATS with JetStream on loopback; `mise run demo:up` starts one here.
    #[arg(long, env = "BOARD_DEV_NATS_URL", default_value = "nats://127.0.0.1:34222")]
    nats_url: String,
    /// Loopback address to serve on.
    #[arg(long, env = "BOARD_DEV_LISTEN", default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    /// The static bearer token, at least 16 printable characters. Default: a fresh random one.
    #[arg(long, env = "BOARD_DEV_TOKEN", hide_env_values = true)]
    token: Option<String>,
    /// Create a board with this name and print its id.
    #[arg(long, value_name = "NAME")]
    create_board: Option<String>,
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "the dev gateway reports its failure to the person running it"
    )
)]
fn main() -> ExitCode {
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(main_inner()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("board-dev failed: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "the dev gateway prints its settings for the person running it"
    )
)]
async fn main_inner() -> Result<()> {
    let args = Args::parse();
    ensure_not_production(&SystemEnv)?;
    ensure_loopback_listen(args.listen)?;
    ensure_loopback_nats(&args.nats_url)?;
    let token = token_or_generate(args.token)?;
    let nats = async_nats::connect(&args.nats_url).await.with_context(|| {
        format!(
            "connect to NATS at {}; start one with `mise run demo:up`",
            args.nats_url
        )
    })?;
    let local = Box::pin(serve_on(nats, token, args.listen)).await?;
    let board = match &args.create_board {
        Some(name) => {
            let id = new_board_id();
            local.create_board(&id, name).await?;
            Some(id)
        }
        None => None,
    };
    eprintln!("board-dev: development only; the token below grants the operator role. Press Ctrl-C to stop.");
    println!("BOARD_ENDPOINT={}", local.endpoint);
    println!("BOARD_TOKEN={}", local.token);
    if let Some(id) = board {
        println!("BOARD_ID={id}");
    }
    tokio::signal::ctrl_c().await.context("wait for Ctrl-C")?;
    Ok(())
}
