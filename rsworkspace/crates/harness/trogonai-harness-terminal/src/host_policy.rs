//! The rules a terminal host follows, apart from anything that runs.

use crate::message::CorrelationId;

pub use crate::constants::{OUTCOME_CAPACITY, QUEUE_CAPACITY};

/// What a host still has on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct IdleFacts {
    /// How many clients are attached.
    pub connected_clients: usize,
    /// How many requests are waiting for an answer.
    pub pending_requests: usize,
    /// How much work is still running.
    pub live_work: usize,
}

/// Whether a host with nothing on it may go away.
#[must_use]
pub const fn idle_eligible(facts: IdleFacts) -> bool {
    facts.connected_clients == 0 && facts.pending_requests == 0 && facts.live_work == 0
}

/// Whether a host is still taking work on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunState {
    /// It is.
    Running,
    /// It is on its way out.
    Stopping,
}

/// What a host's queue holds, and whether it is still taking work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QueueFacts {
    /// How many requests are queued.
    pub queued: usize,
    /// How many it will hold.
    pub capacity: usize,
    /// Whether it is still taking work on.
    pub run: RunState,
}

/// What becomes of one more request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueAdmission {
    /// It is queued.
    Admit,
    /// The queue is full.
    Full,
    /// The host is on its way out.
    Stopping,
}

/// What becomes of one more request on this queue.
#[must_use]
pub const fn classify_queue_admission(facts: QueueFacts) -> QueueAdmission {
    match facts.run {
        RunState::Stopping => QueueAdmission::Stopping,
        RunState::Running if facts.queued >= facts.capacity => QueueAdmission::Full,
        RunState::Running => QueueAdmission::Admit,
    }
}

/// What came of trying to reach the host that is supposed to be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConnectionEvidence {
    /// It answered.
    Connected,
    /// There is nothing to connect to.
    EndpointMissing,
    /// Something is there and it said no.
    Refused,
    /// Something is there and reaching it did not work.
    Failed,
}

/// What came of trying to take the right to be the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockEvidence {
    /// This process has it.
    Acquired,
    /// Somebody else has it.
    Held,
    /// Whether anybody has it cannot be asked on this machine.
    Unavailable,
}

/// What came of asking whether the host named in the leavings is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentityEvidence {
    /// The leavings name nobody.
    Absent,
    /// The process they name is running.
    Live,
    /// The process they name is gone.
    Dead,
    /// Whether it is running cannot be asked on this machine.
    Unverifiable,
}

/// What to do about the host that is supposed to be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reconciliation {
    /// Use the one that answered.
    ReuseConnected,
    /// Somebody else is starting one, so wait for it.
    WaitForAuthority,
    /// Start one.
    StartHost,
    /// Clear what the last one left behind, then start one.
    RemoveStaleThenStart,
    /// A host is running that this process did not expect, so leave its
    /// leavings alone.
    PreserveIdentityConflict,
    /// This machine cannot say, so nothing is decided yet.
    Unavailable,
}

/// What to do, given what was found of the host, the lock and the leavings.
///
/// Nothing is cleared away without both the right to be the host and proof
/// that the last one is gone.
#[must_use]
pub const fn classify_reconciliation(
    connection: ConnectionEvidence,
    lock: LockEvidence,
    identity: IdentityEvidence,
) -> Reconciliation {
    if matches!(connection, ConnectionEvidence::Connected) {
        return Reconciliation::ReuseConnected;
    }
    match lock {
        LockEvidence::Held => Reconciliation::WaitForAuthority,
        LockEvidence::Unavailable => Reconciliation::Unavailable,
        LockEvidence::Acquired => match identity {
            IdentityEvidence::Live | IdentityEvidence::Unverifiable => Reconciliation::PreserveIdentityConflict,
            IdentityEvidence::Absent | IdentityEvidence::Dead => {
                if matches!(connection, ConnectionEvidence::EndpointMissing) {
                    Reconciliation::StartHost
                } else {
                    Reconciliation::RemoveStaleThenStart
                }
            }
        },
    }
}

/// An exchange a host will not take on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum PendingRequestRefusedError {
    /// One already outstanding under that name.
    #[error("an exchange is answered once, so it is outstanding once")]
    DuplicateCorrelation,
    /// As many outstanding as a host will hold.
    #[error("a host owes at most {OUTCOME_CAPACITY} answers at once")]
    CapacityExceeded,
}

/// The name [`PendingRequestRefusedError`] had before every error type ended in `Error`.
pub type PendingRequestRefused = PendingRequestRefusedError;

/// The exchanges a host still owes an answer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingRequests([Option<CorrelationId>; OUTCOME_CAPACITY]);

impl Default for PendingRequests {
    fn default() -> Self {
        Self([None; OUTCOME_CAPACITY])
    }
}

impl PendingRequests {
    /// Take on one more exchange.
    ///
    /// # Errors
    ///
    /// [`PendingRequestRefusedError`] when that exchange is already outstanding, or
    /// when as many are outstanding as a host will hold.
    pub const fn add(&mut self, correlation_id: CorrelationId) -> Result<(), PendingRequestRefusedError> {
        let mut free = None;
        let mut index = 0;
        while index < self.0.len() {
            match self.0[index] {
                Some(existing) if existing.value() == correlation_id.value() => {
                    return Err(PendingRequestRefusedError::DuplicateCorrelation);
                }
                Some(_) => {}
                None if free.is_none() => free = Some(index),
                None => {}
            }
            index += 1;
        }
        match free {
            Some(index) => {
                self.0[index] = Some(correlation_id);
                Ok(())
            }
            None => Err(PendingRequestRefusedError::CapacityExceeded),
        }
    }

    /// Answer one, and say whether it was outstanding.
    pub const fn complete(&mut self, correlation_id: CorrelationId) -> bool {
        self.remove(correlation_id)
    }

    /// Call one off, and say whether it was outstanding.
    pub const fn cancel(&mut self, correlation_id: CorrelationId) -> bool {
        self.remove(correlation_id)
    }

    /// Whether that exchange is outstanding.
    #[must_use]
    pub const fn contains(&self, correlation_id: CorrelationId) -> bool {
        let mut index = 0;
        while index < self.0.len() {
            if let Some(existing) = self.0[index]
                && existing.value() == correlation_id.value()
            {
                return true;
            }
            index += 1;
        }
        false
    }

    /// Drop one, and say whether it was there.
    const fn remove(&mut self, correlation_id: CorrelationId) -> bool {
        let mut index = 0;
        while index < self.0.len() {
            if let Some(existing) = self.0[index]
                && existing.value() == correlation_id.value()
            {
                self.0[index] = None;
                return true;
            }
            index += 1;
        }
        false
    }
}

#[cfg(test)]
mod tests;
