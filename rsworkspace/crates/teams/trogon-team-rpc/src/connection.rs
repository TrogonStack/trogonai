use anyhow::{Result, ensure};
use std::time::Duration;
use trogon_nats::{NatsAuth, NatsConfig, connect_or_fail, tls::NatsTls};
use trogon_std::env::SystemEnv;

fn authenticated_config() -> Result<NatsConfig> {
    let config = NatsConfig::from_env(&SystemEnv);
    ensure!(
        matches!(config.tls, Ok(NatsTls::Enabled { .. })),
        "Team RPC requires NATS TLS"
    );
    ensure!(
        !matches!(config.auth, NatsAuth::None)
            || matches!(
                config.tls,
                Ok(NatsTls::Enabled {
                    client_cert: Some(_),
                    ..
                })
            ),
        "Team RPC requires NATS credentials or a client certificate"
    );
    Ok(config)
}

/// Open the Team host connection. Workers have separate, restricted credentials.
pub async fn authenticated_client() -> Result<async_nats::Client> {
    let client = connect_or_fail(&authenticated_config()?, Duration::from_secs(10))
        .await
        .map_err(|_| anyhow::anyhow!("cannot connect to Team broker"))?;
    Ok(client)
}

/// Restrict ACP JetStream request and consumer replies to the same partition
/// as Peer RPCs. A worker must never need a subscription to all broker inboxes.
pub async fn authenticated_worker(worker: &trogon_peer_nats::PeerRequesterConfig) -> Result<async_nats::Client> {
    let prefix = trogon_nats::DottedNatsToken::new(format!(
        "_INBOX.{}.{}.{}",
        worker.account().tenant().as_str(),
        worker.caller().as_str(),
        worker.connection().as_str()
    ))?;
    let deadline = Duration::from_secs(10);
    tokio::time::timeout(
        deadline,
        trogon_nats::connect_with_inbox_prefix(&authenticated_config()?, deadline, &prefix),
    )
    .await
    .map_err(|_| anyhow::anyhow!("worker connection timed out"))?
    .map_err(|_| anyhow::anyhow!("cannot connect to worker broker"))
}
