//! Detect reuse of configured identities before opening the broker.
//!
//! The operator must still ensure distinct credentials map to distinct
//! principals. Configured path overlap is refused here so least privilege
//! cannot silently collapse across journal, Session, or release roles.

use trogon_nats::NatsConfig;

use super::{JournalLeaseBootConfig, JournalLeaseBootError, JournalLeaseStoreBoot};
use crate::SessionLeaseBootConfig;
use crate::session_lease_boot::identity::overlap;

impl JournalLeaseBootConfig {
    /// Refuse journal identities that reuse the release NATS principal material.
    pub fn require_separate_release(&self, release: &NatsConfig) -> Result<(), JournalLeaseBootError> {
        for config in self.nats_configs() {
            if overlap(config, release) {
                return Err(JournalLeaseBootError::SharedReleaseIdentity);
            }
        }
        Ok(())
    }

    /// Refuse journal identities and xkeys that reuse Session lease boot material.
    pub fn require_separate_session(&self, session: &SessionLeaseBootConfig) -> Result<(), JournalLeaseBootError> {
        for config in self.nats_configs() {
            if overlap(config, session.issuer_nats()) || overlap(config, session.monitor_nats()) {
                return Err(JournalLeaseBootError::SharedSessionIdentity);
            }
        }
        if self.primary.issuer_xkey.public_key() == session.issuer_public_key()
            || self.recoveries.issuer_xkey.public_key() == session.issuer_public_key()
        {
            return Err(JournalLeaseBootError::SharedSessionXkey);
        }
        Ok(())
    }

    /// Refuse a journal xkey that matches the release sealer.
    pub fn require_separate_release_xkey(&self, release_public: &str) -> Result<(), JournalLeaseBootError> {
        if self.primary.issuer_xkey.public_key() == release_public
            || self.recoveries.issuer_xkey.public_key() == release_public
        {
            return Err(JournalLeaseBootError::SharedReleaseXkey);
        }
        Ok(())
    }
}

impl JournalLeaseStoreBoot {
    pub(super) fn nats_configs(&self) -> [&NatsConfig; 3] {
        [&self.issuer_nats, &self.monitor_nats, &self.history_nats]
    }
}

impl JournalLeaseBootConfig {
    pub(super) fn nats_configs(&self) -> [&NatsConfig; 6] {
        [
            &self.primary.issuer_nats,
            &self.primary.monitor_nats,
            &self.primary.history_nats,
            &self.recoveries.issuer_nats,
            &self.recoveries.monitor_nats,
            &self.recoveries.history_nats,
        ]
    }
}

pub(super) fn require_distinct_store_roles(store: &JournalLeaseStoreBoot) -> Result<(), JournalLeaseBootError> {
    let configs = store.nats_configs();
    for (index, first) in configs.iter().enumerate() {
        for second in &configs[index + 1..] {
            if overlap(first, second) {
                return Err(JournalLeaseBootError::SharedCredentials);
            }
        }
    }
    Ok(())
}

pub(super) fn require_distinct_boot_roles(
    primary: &JournalLeaseStoreBoot,
    recoveries: &JournalLeaseStoreBoot,
) -> Result<(), JournalLeaseBootError> {
    require_distinct_store_roles(primary)?;
    require_distinct_store_roles(recoveries)?;
    for first in primary.nats_configs() {
        for second in recoveries.nats_configs() {
            if overlap(first, second) {
                return Err(JournalLeaseBootError::SharedCredentials);
            }
        }
    }
    if primary.issuer_xkey.public_key() == recoveries.issuer_xkey.public_key() {
        return Err(JournalLeaseBootError::SharedJournalXkey);
    }
    Ok(())
}
