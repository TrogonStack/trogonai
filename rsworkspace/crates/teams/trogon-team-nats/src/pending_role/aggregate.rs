use trogon_decider_runtime::Evolve;

use super::PendingRoleError;
use super::constants::MAX_ATTEMPTS;
use super::event::PendingRoleEvent;
use super::types::{PendingRoleRequest, PendingRoleStatus, PendingRoleView};

/// Replay of one pending private-role request. Default is an absent entry.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PendingRoleAggregate {
    pub revision: u64,
    pub request: Option<PendingRoleRequest>,
    pub attempts: u32,
    pub next_attempt_ms: u64,
    pub status: PendingRoleStatus,
}

impl Default for PendingRoleAggregate {
    fn default() -> Self {
        Self {
            revision: 0,
            request: None,
            attempts: 0,
            next_attempt_ms: 0,
            status: PendingRoleStatus::Pending,
        }
    }
}

impl PendingRoleAggregate {
    pub(crate) fn view(&self) -> Option<PendingRoleView> {
        Some(PendingRoleView {
            revision: self.revision,
            request: self.request.clone()?,
            attempts: self.attempts,
            next_attempt_ms: self.next_attempt_ms,
            status: self.status.clone(),
        })
    }

    pub(crate) fn is_present(&self) -> bool {
        self.request.is_some()
    }
}

impl Evolve<PendingRoleEvent> for PendingRoleAggregate {
    type Error = PendingRoleError;

    fn evolve(mut self, event: &PendingRoleEvent) -> Result<Self, Self::Error> {
        let next = self.revision.checked_add(1).ok_or(PendingRoleError::InvalidHistory)?;
        match event {
            PendingRoleEvent::Enqueued(enqueued) => {
                if self.is_present() || enqueued.revision != next || next != 1 {
                    return Err(PendingRoleError::InvalidHistory);
                }
                let request = enqueued
                    .request
                    .clone()
                    .into_request()
                    .map_err(|_| PendingRoleError::InvalidHistory)?;
                request.validate().map_err(|_| PendingRoleError::InvalidHistory)?;
                self.revision = enqueued.revision;
                self.next_attempt_ms = request.created_at_ms;
                self.attempts = 0;
                self.status = PendingRoleStatus::Pending;
                self.request = Some(request);
            }
            PendingRoleEvent::Attempted(attempted) => {
                if !matches!(self.status, PendingRoleStatus::Pending) || !self.is_present() {
                    return Err(PendingRoleError::InvalidHistory);
                }
                let attempted_at = attempted
                    .next_attempt_ms
                    .checked_sub(super::constants::MIN_ATTEMPT_GAP_MS)
                    .ok_or(PendingRoleError::InvalidHistory)?;
                if attempted_at
                    >= self
                        .request
                        .as_ref()
                        .ok_or(PendingRoleError::InvalidHistory)?
                        .expires_at_ms
                    || attempted.revision != next
                    || attempted.attempts == 0
                    || attempted.attempts != self.attempts.saturating_add(1)
                    || attempted.attempts > MAX_ATTEMPTS
                    || attempted_at < self.next_attempt_ms
                {
                    return Err(PendingRoleError::InvalidHistory);
                }
                self.revision = attempted.revision;
                self.attempts = attempted.attempts;
                self.next_attempt_ms = attempted.next_attempt_ms;
            }
            PendingRoleEvent::Accepted(accepted) => {
                if !matches!(self.status, PendingRoleStatus::Pending) || !self.is_present() {
                    return Err(PendingRoleError::InvalidHistory);
                }
                if accepted.revision != next
                    || accepted.message_id.trim().is_empty()
                    || accepted.message_id.trim() != accepted.message_id
                    || accepted.message_id.len() > super::constants::MAX_ID_LEN
                    || accepted.message_id.chars().any(char::is_control)
                {
                    return Err(PendingRoleError::InvalidHistory);
                }
                self.revision = accepted.revision;
                self.status = PendingRoleStatus::Accepted(accepted.message_id.clone());
            }
            PendingRoleEvent::Expired(expired) => {
                if !matches!(self.status, PendingRoleStatus::Pending) || !self.is_present() {
                    return Err(PendingRoleError::InvalidHistory);
                }
                if expired.revision != next {
                    return Err(PendingRoleError::InvalidHistory);
                }
                self.revision = expired.revision;
                self.status = PendingRoleStatus::Expired;
            }
        }
        Ok(self)
    }
}
