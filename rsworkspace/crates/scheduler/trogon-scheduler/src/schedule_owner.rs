use sha2::{Digest, Sha256};
use trogon_decider_runtime::CommandPrincipal;
use uuid::Uuid;

use crate::commands::domain::ScheduleId;

/// The scheduler UUID namespace for a verified principal within one tenant account.
///
/// Use the principal derived from the delivered subject (ADR 0082), including
/// its mapped id. A client cannot choose the principal through message fields.
/// The UUID starts with the first eight bytes of SHA-256 over UTF-8 `kind:id`.
/// The remaining eight bytes are a unique, owner-assigned big-endian number.
/// Grant each principal publish access only to its own command subject. Keep
/// direct access to the event store and projection backends inside the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleOwner([u8; 8]);

impl ScheduleOwner {
    pub fn from_principal(principal: &CommandPrincipal) -> Self {
        let digest = Sha256::digest(principal.to_string());
        let mut prefix = [0; 8];
        prefix.copy_from_slice(&digest[..8]);
        Self(prefix)
    }

    /// Allocate a new number for every revision. Never recycle a removed id.
    pub fn schedule_id(self, number: u64) -> ScheduleId {
        ScheduleId::from(Uuid::from_u64_pair(u64::from_be_bytes(self.0), number))
    }

    pub fn owns(self, id: &ScheduleId) -> bool {
        id.as_uuid().as_bytes().starts_with(&self.0)
    }

    pub(crate) fn owns_key(self, key: &str) -> bool {
        ScheduleId::from_recorded(key).is_ok_and(|id| self.owns(&id) && id.storage_key() == key)
    }

    #[cfg(feature = "postgres")]
    pub(crate) fn key_prefix(self) -> String {
        format!("{:016x}", u64::from_be_bytes(self.0))
    }
}

#[cfg(test)]
mod tests;
