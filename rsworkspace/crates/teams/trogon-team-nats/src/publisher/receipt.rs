use std::num::NonZeroU64;

use crate::publisher::SessionOwnerRecord;

/// Original write revisions for read-only verification of exclusive ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExclusiveSessionRevisions {
    pub assignment: NonZeroU64,
    pub binding: NonZeroU64,
}

/// An exact teardown receipt for one immutable Team Session binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignedSessionBinding {
    pub(crate) binding_revision: u64,
    pub(crate) expected: SessionOwnerRecord,
}

impl AssignedSessionBinding {
    /// Remaining time before the host refuses this assignment, including after owner loss.
    pub fn remaining_lifetime(&self) -> Result<std::time::Duration, trogon_team_service::TeamServiceError> {
        let pin = self
            .expected
            .assignment
            .as_ref()
            .ok_or(trogon_team_service::TeamServiceError::InvalidInput)?;
        Ok(std::time::Duration::from_millis(
            pin.expires_at_ms.saturating_sub(super::session_assignment::now_ms()?),
        ))
    }

    pub fn binding_revision(&self) -> u64 {
        self.binding_revision
    }
}
