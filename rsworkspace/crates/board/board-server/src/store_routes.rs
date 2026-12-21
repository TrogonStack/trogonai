use std::env::VarError;

use anyhow::{Context, Result, ensure};
use board_runtime::Store;
use serde::Deserialize;
use trogon_nats::{Location, NatsAuth, NatsConfig};
use trogon_std::env::ReadEnv;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Peer {
    boards: Vec<String>,
    nats_url: String,
    credentials_file: std::path::PathBuf,
}

pub(super) async fn configure(local: Store, env: &impl ReadEnv) -> Result<Store> {
    let json = match env.var(super::constants::BOARD_STORE_PEERS) {
        Ok(value) => value,
        Err(VarError::NotPresent) => return Ok(local),
        Err(VarError::NotUnicode(_)) => anyhow::bail!("invalid Board store peer configuration"),
    };
    let peers: Vec<Peer> = serde_json::from_str(&json).context("invalid Board store peer configuration")?;
    let mut routes = Vec::new();
    for peer in peers {
        ensure!(!peer.boards.is_empty(), "a Board store peer needs a board");
        let config = NatsConfig {
            servers: vec![peer.nats_url],
            auth: NatsAuth::Credentials(Location::Path(peer.credentials_file)),
            tls: NatsConfig::from_env(env).tls,
        };
        let client = trogon_nats::connect(&config, std::time::Duration::from_secs(5)).await?;
        let context = async_nats::jetstream::new(client);
        routes.extend(peer.boards.into_iter().map(|board| (board, context.clone())));
    }
    local.with_board_routes(routes)
}
