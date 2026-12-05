//! Nonce tombstone retention and pruning rules.
//!
//! A consumed invocation nonce stays retained through the grant's maximum
//! acknowledged expiry plus a safety margin. Pruning is an explicit,
//! fail-closed decision: it requires a terminal grant root, no owner in
//! flight, no possible renewal, durably accepted completion facts, and a
//! synchronized clock.

use std::time::{Duration, SystemTime};

/// Safety margin added to the maximum acknowledged grant expiry.
pub const NONCE_RETENTION_SAFETY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NonceRetentionError {
    #[error("renewal cannot shorten nonce retention")]
    ShortensRetention,
    #[error("a revoked grant root cannot be renewed")]
    Revoked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NoncePruneRefusal {
    #[error("service clock is not synchronized")]
    ClockUncertain,
    #[error("maximum acknowledged grant expiry is unknown")]
    ExpiryUnknown,
    #[error("nonce retention window is still open")]
    RetentionWindowOpen,
    #[error("grant root is not terminal")]
    RootNotTerminal,
    #[error("an owner is still in flight")]
    OwnerInFlight,
    #[error("a renewal can still commit")]
    RenewalOpen,
    #[error("required completion facts are not durably accepted")]
    CompletionNotAccepted,
}

/// Retention state for one grant's consumed invocation nonces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NonceRetention {
    max_acknowledged_expiry: Option<SystemTime>,
    root_terminal: bool,
    revoked: bool,
    renewal_closed: bool,
    owner_in_flight: bool,
    completion_accepted: bool,
    clock_synchronized: bool,
}

impl NonceRetention {
    pub const fn new(max_acknowledged_expiry: Option<SystemTime>) -> Self {
        Self {
            max_acknowledged_expiry,
            root_terminal: false,
            revoked: false,
            renewal_closed: false,
            owner_in_flight: true,
            completion_accepted: false,
            clock_synchronized: false,
        }
    }

    pub const fn with_root_terminal(mut self, root_terminal: bool) -> Self {
        self.root_terminal = root_terminal;
        self
    }

    pub const fn with_renewal_closed(mut self, renewal_closed: bool) -> Self {
        self.renewal_closed = renewal_closed;
        self
    }

    pub const fn with_owner_in_flight(mut self, owner_in_flight: bool) -> Self {
        self.owner_in_flight = owner_in_flight;
        self
    }

    pub const fn with_completion_accepted(mut self, completion_accepted: bool) -> Self {
        self.completion_accepted = completion_accepted;
        self
    }

    pub const fn with_clock_synchronized(mut self, clock_synchronized: bool) -> Self {
        self.clock_synchronized = clock_synchronized;
        self
    }

    pub const fn max_acknowledged_expiry(&self) -> Option<SystemTime> {
        self.max_acknowledged_expiry
    }

    /// The instant through which every consumed nonce must stay retained.
    pub fn retain_until(&self) -> Option<SystemTime> {
        self.max_acknowledged_expiry
            .and_then(|expiry| expiry.checked_add(NONCE_RETENTION_SAFETY_MARGIN))
    }

    /// Extends retention. A renewal can retain receipts longer, never shorter.
    pub fn renew(&mut self, max_acknowledged_expiry: SystemTime) -> Result<(), NonceRetentionError> {
        if self.revoked {
            return Err(NonceRetentionError::Revoked);
        }
        if self
            .max_acknowledged_expiry
            .is_some_and(|current| max_acknowledged_expiry < current)
        {
            return Err(NonceRetentionError::ShortensRetention);
        }
        self.max_acknowledged_expiry = Some(max_acknowledged_expiry);
        Ok(())
    }

    /// Revocation closes the root immediately but keeps spent ids retained.
    pub fn revoke(&mut self) {
        self.root_terminal = true;
        self.revoked = true;
        self.renewal_closed = true;
    }

    pub fn may_prune(&self, now: SystemTime) -> Result<(), NoncePruneRefusal> {
        if !self.clock_synchronized {
            return Err(NoncePruneRefusal::ClockUncertain);
        }
        let retain_until = self.retain_until().ok_or(NoncePruneRefusal::ExpiryUnknown)?;
        if now < retain_until {
            return Err(NoncePruneRefusal::RetentionWindowOpen);
        }
        if !self.root_terminal {
            return Err(NoncePruneRefusal::RootNotTerminal);
        }
        if self.owner_in_flight {
            return Err(NoncePruneRefusal::OwnerInFlight);
        }
        if !self.renewal_closed {
            return Err(NoncePruneRefusal::RenewalOpen);
        }
        if !self.completion_accepted {
            return Err(NoncePruneRefusal::CompletionNotAccepted);
        }
        Ok(())
    }
}
