//! Open protected storage and lend [`HandoffJournalConnections`].

use std::fmt;

use async_nats::jetstream::Context;
use trogon_model_access::provider_connection::monitored_journal::{HandoffJournalConnections, JournalConnections};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};
use trogon_secrets_client::{JournalLeaseClientConfig, TenantAccount};

use super::config::{HandoffJournalConfig, HolderNats};
use super::constants::NATS_TIMEOUT;
use super::error::HandoffJournalConfigError;
use super::pins::{HandoffJournalHolder, HandoffJournalPins};

/// Connected journal holder material that can lend [`HandoffJournalConnections`].
///
/// Owns the three protected storage contexts and the dedicated monitor/lease
/// identities. Host pins determine lease store and permission per role.
pub struct HandoffJournalBoot {
    tenant: TenantAccount,
    sender: HolderBoot,
    recipient: HolderBoot,
    recovery: HolderBoot,
}

struct HolderBoot {
    monitor: NatsConfig,
    lease_nats: NatsConfig,
    storage: Context,
    lease: JournalLeaseClientConfig,
}

impl HandoffJournalBoot {
    /// Connect each holder's protected storage identity and bind lease configs
    /// from host pins. Monitor and lease stay as configs for the journal
    /// supervisor to open under its own inbox prefixes.
    pub async fn connect(
        config: HandoffJournalConfig,
        pins: HandoffJournalPins,
    ) -> Result<Self, HandoffJournalConfigError> {
        pins.validate()?;
        let sender = HolderBoot::open(config.sender, &pins, HandoffJournalHolder::Sender).await?;
        let recipient = HolderBoot::open(config.recipient, &pins, HandoffJournalHolder::Recipient).await?;
        let recovery = HolderBoot::open(config.recovery, &pins, HandoffJournalHolder::Recovery).await?;
        Ok(Self {
            tenant: pins.tenant,
            sender,
            recipient,
            recovery,
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    /// Borrow the three holders as Model Access journal connections.
    pub fn connections(&self) -> HandoffJournalConnections<'_> {
        HandoffJournalConnections {
            sender: self.sender.connections(),
            recipient: self.recipient.connections(),
            recovery: self.recovery.connections(),
        }
    }
}

impl HolderBoot {
    async fn open(
        nats: HolderNats,
        pins: &HandoffJournalPins,
        holder: HandoffJournalHolder,
    ) -> Result<Self, HandoffJournalConfigError> {
        let lease = pins.lease_for(holder)?;
        let storage = connect_storage(&nats.storage, holder).await?;
        Ok(Self {
            monitor: nats.monitor,
            lease_nats: nats.lease,
            storage,
            lease,
        })
    }

    fn connections(&self) -> JournalConnections<'_> {
        JournalConnections {
            storage: &self.storage,
            monitor: &self.monitor,
            workload: &self.lease_nats,
            lease: self.lease.clone(),
        }
    }
}

async fn connect_storage(
    config: &NatsConfig,
    holder: HandoffJournalHolder,
) -> Result<Context, HandoffJournalConfigError> {
    crate::operator::validate_nats_security(config)
        .map_err(|_| HandoffJournalConfigError::InvalidIdentity { role: "storage" })?;
    let inbox = DottedNatsToken::new(holder.storage_inbox()).map_err(|_| HandoffJournalConfigError::StorageInbox)?;
    let client = connect_once_with_inbox_prefix(config, config.auth.clone(), NATS_TIMEOUT, &inbox)
        .await
        .map_err(|_| HandoffJournalConfigError::StorageConnection)?;
    Ok(async_nats::jetstream::new(client))
}

impl fmt::Debug for HandoffJournalBoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandoffJournalBoot")
            .field("tenant", &self.tenant)
            .field("sender_store", &self.sender.lease.store())
            .field("recipient_store", &self.recipient.lease.store())
            .field("recovery_store", &self.recovery.lease.store())
            .field("sender_service", &self.sender.lease.runtime_service())
            .field("recipient_service", &self.recipient.lease.runtime_service())
            .field("recovery_service", &self.recovery.lease.runtime_service())
            .finish()
    }
}
