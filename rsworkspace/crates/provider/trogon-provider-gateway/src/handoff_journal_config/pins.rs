//! Host-supplied tenant and principal pins for journal holders.
//!
//! Store and permission are derived from the holder role. Operators never
//! select them in the credential document.

use trogon_secrets_client::{
    JournalLeaseClientConfig, JournalLeasePermission, JournalLeaseStore, RuntimeService, ServiceXkey, TenantAccount,
};

use super::error::HandoffJournalConfigError;

/// Public keys of the two independent journal lease issuers.
pub struct JournalIssuers {
    pub primary: ServiceXkey,
    pub recovery: ServiceXkey,
}

/// Trusted host pins for one managed handoff's three journal holders.
///
/// The host supplies the authenticated tenant and the admitted runtime
/// principals. Recovery runs under the sender principal and a separate issuer key. The recipient must stay distinct.
#[derive(Clone, Debug)]
pub struct HandoffJournalPins {
    pub tenant: TenantAccount,
    pub primary_xkey: ServiceXkey,
    pub recovery_xkey: ServiceXkey,
    pub sender: RuntimeService,
    pub recipient: RuntimeService,
}

/// Which of the three independent journal holders a connection set belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoffJournalHolder {
    Sender,
    Recipient,
    Recovery,
}

impl HandoffJournalHolder {
    pub const fn store(self) -> JournalLeaseStore {
        match self {
            Self::Sender | Self::Recipient => JournalLeaseStore::PrimaryCompletions,
            Self::Recovery => JournalLeaseStore::SenderRecoveries,
        }
    }

    pub const fn permission(self) -> JournalLeasePermission {
        JournalLeasePermission::Writer
    }

    pub(super) const fn storage_inbox(self) -> &'static str {
        match self {
            Self::Sender => "_INBOX.sender-data",
            Self::Recipient => "_INBOX.recipient-data",
            Self::Recovery => "_INBOX.recovery-data",
        }
    }
}

impl HandoffJournalPins {
    /// Refuse a recipient principal shared with sender or recovery.
    pub fn validate(&self) -> Result<(), HandoffJournalConfigError> {
        if self.sender == self.recipient || self.primary_xkey.public_key() == self.recovery_xkey.public_key() {
            return Err(HandoffJournalConfigError::Pins);
        }
        Ok(())
    }

    pub fn lease_for(
        &self,
        holder: HandoffJournalHolder,
    ) -> Result<JournalLeaseClientConfig, HandoffJournalConfigError> {
        self.validate()?;
        let (runtime_service, issuer) = match holder {
            HandoffJournalHolder::Sender => (&self.sender, &self.primary_xkey),
            HandoffJournalHolder::Recipient => (&self.recipient, &self.primary_xkey),
            HandoffJournalHolder::Recovery => (&self.sender, &self.recovery_xkey),
        };
        Ok(JournalLeaseClientConfig::new(
            self.tenant.clone(),
            runtime_service.clone(),
            holder.store(),
            holder.permission(),
            issuer.clone(),
        ))
    }
}
