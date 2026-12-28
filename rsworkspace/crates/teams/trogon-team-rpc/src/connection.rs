use anyhow::{Result, ensure};
use std::time::Duration;
use trogon_nats::{NatsAuth, NatsConfig, connect_or_fail, tls::NatsTls};
use trogon_std::env::SystemEnv;

/// Connect with the credential of this process. Use separate identities for the host and each worker.
pub async fn authenticated_client() -> Result<async_nats::Client> {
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
    let client = connect_or_fail(&config, Duration::from_secs(10))
        .await
        .map_err(|_| anyhow::anyhow!("cannot connect to Team broker"))?;
    Ok(client)
}
