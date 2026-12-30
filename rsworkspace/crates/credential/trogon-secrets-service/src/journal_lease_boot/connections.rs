//! Connect dedicated journal lease identities with scoped reply inboxes.

use async_nats::Client;
use nkeys::XKey;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_inbox_prefix};

use super::constants::{
    PRIMARY_HISTORY_INBOX, PRIMARY_ISSUER_INBOX, PRIMARY_MONITOR_INBOX, RECOVERY_HISTORY_INBOX, RECOVERY_ISSUER_INBOX,
    RECOVERY_MONITOR_INBOX,
};
use super::{JournalLeaseBootConfig, JournalLeaseBootError, JournalLeaseStoreBoot};
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::journal_lease_issuer::JournalLeaseInventory;

/// Dedicated issue, monitor, and history connections for one journal store.
pub struct JournalLeaseStoreConnections {
    pub issue: Client,
    pub monitor: Client,
    pub history: Client,
    pub xkey: XKey,
    pub inventory: JournalLeaseInventory,
}

/// Connected material for both complementary journal stores.
pub struct JournalLeaseBootConnections {
    pub primary: JournalLeaseStoreConnections,
    pub recoveries: JournalLeaseStoreConnections,
}

impl JournalLeaseBootConfig {
    /// Opens the six dedicated identities and returns each store's inventory. Never falls back to release or Session connections.
    pub async fn connect(self) -> Result<JournalLeaseBootConnections, JournalLeaseBootError> {
        let primary = self.primary.connect_store().await?;
        let recoveries = self.recoveries.connect_store().await?;
        Ok(JournalLeaseBootConnections { primary, recoveries })
    }
}

impl JournalLeaseStoreBoot {
    async fn connect_store(self) -> Result<JournalLeaseStoreConnections, JournalLeaseBootError> {
        let roles = self.connection_roles();
        let issue = connect_role(&self.issuer_nats, roles.issuer_inbox, roles.issuer).await?;
        let monitor = connect_role(&self.monitor_nats, roles.monitor_inbox, roles.monitor).await?;
        let history = connect_role(&self.history_nats, roles.history_inbox, roles.history).await?;
        Ok(JournalLeaseStoreConnections {
            issue,
            monitor,
            history,
            xkey: self.issuer_xkey,
            inventory: self.inventory,
        })
    }

    fn connection_roles(&self) -> StoreConnectionRoles {
        match self.store {
            JournalStore::PrimaryCompletions => StoreConnectionRoles {
                issuer: "primary issuer",
                monitor: "primary monitor",
                history: "primary history",
                issuer_inbox: PRIMARY_ISSUER_INBOX,
                monitor_inbox: PRIMARY_MONITOR_INBOX,
                history_inbox: PRIMARY_HISTORY_INBOX,
            },
            JournalStore::SenderRecoveries => StoreConnectionRoles {
                issuer: "recovery issuer",
                monitor: "recovery monitor",
                history: "recovery history",
                issuer_inbox: RECOVERY_ISSUER_INBOX,
                monitor_inbox: RECOVERY_MONITOR_INBOX,
                history_inbox: RECOVERY_HISTORY_INBOX,
            },
        }
    }
}

struct StoreConnectionRoles {
    issuer: &'static str,
    monitor: &'static str,
    history: &'static str,
    issuer_inbox: &'static str,
    monitor_inbox: &'static str,
    history_inbox: &'static str,
}

async fn connect_role(
    config: &NatsConfig,
    prefix: &'static str,
    role: &'static str,
) -> Result<Client, JournalLeaseBootError> {
    let inbox = DottedNatsToken::new(prefix).map_err(|_| JournalLeaseBootError::Connect { role })?;
    connect_once_with_inbox_prefix(config, config.auth.clone(), NATS_CONNECT_TIMEOUT, &inbox)
        .await
        .map_err(|_| JournalLeaseBootError::Connect { role })
}

#[cfg(test)]
mod tests;
