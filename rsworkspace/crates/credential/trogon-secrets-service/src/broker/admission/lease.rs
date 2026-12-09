//! The live lease returned with an admitted acquisition.

use std::time::Instant;

use super::super::ports::AdmissionLease;
use super::facts::{AdmissionError, ObservedFacts};

/// The exact facts admitted, plus the bounded deadline derived from them.
///
/// `require_live` is the synchronous check. `reauthorize` reloads the facts
/// and compares them with this snapshot after asynchronous work.
#[derive(Clone, Debug)]
pub struct AdmissionLeaseState {
    pub(crate) facts: ObservedFacts,
    deadline: Instant,
}

impl AdmissionLeaseState {
    pub(crate) fn new(facts: ObservedFacts, deadline: Instant) -> Self {
        Self { facts, deadline }
    }

    /// The observations this lease is bound to.
    pub(crate) fn facts(&self) -> &ObservedFacts {
        &self.facts
    }
}

impl AdmissionLease for AdmissionLeaseState {
    type Error = AdmissionError;

    fn require_live(&self) -> Result<(), Self::Error> {
        if Instant::now() >= self.deadline {
            return Err(AdmissionError::Stale);
        }
        Ok(())
    }

    fn deadline(&self) -> Instant {
        self.deadline
    }
}
