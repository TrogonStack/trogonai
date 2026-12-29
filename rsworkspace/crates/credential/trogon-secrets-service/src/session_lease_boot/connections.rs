//! NATS reply subjects are part of the issuer and monitor access policies.

use async_nats::Client;
use nkeys::XKey;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};

use super::SessionLeaseBootConfig;
use crate::{SecretsServiceError, constants::NATS_CONNECT_TIMEOUT};

impl SessionLeaseBootConfig {
    pub(crate) async fn connect(self) -> Result<(Client, Client, XKey), SecretsServiceError> {
        let (issuer, monitor, key) = self.into_parts();
        let issuer = connect_role(&issuer, "_INBOX.issuer", || SecretsServiceError::SessionLeaseConnect).await?;
        let monitor = connect_role(&monitor, "_INBOX.monitor", || {
            SecretsServiceError::SessionMonitorConnect
        })
        .await?;
        Ok((issuer, monitor, key))
    }
}

async fn connect_role(
    config: &NatsConfig,
    prefix: &'static str,
    failure: fn() -> SecretsServiceError,
) -> Result<Client, SecretsServiceError> {
    let inbox = DottedNatsToken::new(prefix).map_err(|_| failure())?;
    connect_once_with_inbox_prefix(config, config.auth.clone(), NATS_CONNECT_TIMEOUT, &inbox)
        .await
        .map_err(|_| failure())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionLeaseBootError;
    use crate::session_lease_boot_wire::{SessionLeaseBootWire, SessionLeaseNatsWire};
    use serde_json::json;
    use trogon_nats::{NatsTls, NatsToken, test_support::TlsJetStreamCluster};
    use trogon_std::{env::InMemoryEnv, fs::MemFs};

    fn mapped_role(config: &NatsConfig) -> SessionLeaseNatsWire {
        let Ok(NatsTls::Enabled {
            ca: Some(ca),
            client_cert: Some(cert),
        }) = &config.tls
        else {
            panic!("cluster must map each client certificate to a role");
        };
        SessionLeaseNatsWire {
            url: Some(config.servers.join(",")),
            tls_ca: Some(ca.path().unwrap().display().to_string()),
            tls_cert: Some(cert.cert.path().unwrap().display().to_string()),
            tls_key: Some(cert.key.path().unwrap().display().to_string()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn boot_connections_receive_only_on_their_own_scoped_inboxes() {
        let issuer = NatsToken::new("issuer").unwrap();
        let monitor = NatsToken::new("monitor").unwrap();
        let cluster = TlsJetStreamCluster::start(&[
            (
                issuer.clone(),
                json!({"publish": ["$JS.API.INFO"], "subscribe": ["_INBOX.issuer.>"]}),
            ),
            (
                monitor.clone(),
                json!({"publish": ["$JS.API.INFO"], "subscribe": ["_INBOX.monitor.>"]}),
            ),
        ])
        .await;
        let fs = MemFs::new();
        let env = InMemoryEnv::new();
        fs.insert("/run/issuer", XKey::new().seed().unwrap());
        let wire = SessionLeaseBootWire {
            issuer_nats: mapped_role(&cluster.config(&issuer).unwrap()),
            monitor_nats: mapped_role(&cluster.config(&monitor).unwrap()),
            xkey_seed: Some("file:///run/issuer".into()),
        };
        let mut shared = wire.clone();
        shared.monitor_nats.tls_key.clone_from(&shared.issuer_nats.tls_key);
        assert!(matches!(
            SessionLeaseBootConfig::from_wire(shared, &env, &fs),
            Err(SessionLeaseBootError::SharedCredentials)
        ));
        let boot = SessionLeaseBootConfig::from_wire(wire, &env, &fs).unwrap();
        let (issuer, monitor, _) = boot.connect().await.unwrap();
        for (client, prefix) in [(issuer, "_INBOX.issuer."), (monitor, "_INBOX.monitor.")] {
            assert!(client.new_inbox().starts_with(prefix));
            async_nats::jetstream::new(client).query_account().await.unwrap();
        }
    }
}
