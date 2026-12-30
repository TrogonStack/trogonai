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
mod tests;
