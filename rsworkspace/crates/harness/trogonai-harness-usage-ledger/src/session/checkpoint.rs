//! Writing a session's account down before it is asked for.
//!
//! The asymmetry is deliberate. Reserving an invocation *requires* the write,
//! because an unrecorded reservation is a request nobody knows happened, and a
//! reservation that cannot be written is given back rather than made. Everything
//! afterwards is best effort, because the request has already been made by then
//! and refusing to record what came back would be losing more, not less. A best
//! effort write that fails still costs the session its claim to a whole total.
//!
//! [`DurableLedger::apply_generation`] is where this meets the profile ledger,
//! and it is the one path that will not count a cost it has not first made
//! recoverable. A session with a checkpoint but no profile leaves the fact in
//! the backlog and the generation outstanding on purpose: the pending list is
//! then the only bridge across a crash, and counting the cost would take it
//! away.

use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::{GenerationId, GenerationRecord};

use crate::report::is_reportable;
use crate::session::ledger::{DeliveryOutcome, LedgerAccess, LedgerError};
use crate::session::publication::{PublicationResult, Publisher};
use crate::session::usage::{GatewayOrigin, Sequence, Snapshot, TeamName};

mod constants;
use constants::TRACE_SCOPE;

/// Why a session's account was not written down.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the usage checkpoint was not written: {reason}")]
pub struct CheckpointError {
    /// What the store said.
    pub reason: String,
}

impl CheckpointError {
    /// A refusal, in whatever terms the store put it.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

/// Whoever can put a session's account somewhere it survives a crash.
///
/// An implementor returns only once the snapshot is durable, and must not keep
/// it: it is a borrowed still of a ledger that is still being written to.
#[async_trait(?Send)]
pub trait CheckpointWriter {
    /// Writes one snapshot down.
    ///
    /// # Errors
    ///
    /// [`CheckpointError`] when the snapshot is not durable, which the caller
    /// treats as the session having lost its claim to a complete account.
    async fn persist(&self, snapshot: &Snapshot) -> Result<(), CheckpointError>;
}

/// Why a durable step did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurableError {
    /// The ledger itself refused.
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    /// The account could not be written down, so the step was not taken.
    #[error(transparent)]
    Checkpoint(#[from] CheckpointError),
    /// A published fact could not be made recoverable, so it was not counted.
    #[error("a generation was published with no way to recover it")]
    RecoveryUnavailable,
}

/// A ledger that writes itself down as it changes.
pub struct DurableLedger<'a> {
    ledger: &'a dyn LedgerAccess,
    checkpoints: &'a dyn CheckpointWriter,
    publisher: Option<&'a Publisher<'a>>,
    tracer: Tracer,
}

impl<'a> DurableLedger<'a> {
    /// Builds a ledger that checkpoints itself through `checkpoints`.
    #[must_use]
    pub fn new(ledger: &'a dyn LedgerAccess, checkpoints: &'a dyn CheckpointWriter) -> Self {
        Self {
            ledger,
            checkpoints,
            publisher: None,
            tracer: Tracer::disabled(),
        }
    }

    /// The same, also telling the local profile what the session spent.
    #[must_use]
    pub const fn publishing_to(mut self, publisher: &'a Publisher<'a>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    /// Reports what each checkpoint settled.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Writes the account down, and says whether it got there.
    pub async fn persist_checkpoint(&self) -> bool {
        self.persist_best_effort().await
    }

    /// Takes an invocation number that survives a crash.
    ///
    /// The number is given back if the checkpoint cannot be written, because a
    /// reservation nobody can recover is worse than no reservation: it leaves
    /// the ledger waiting on a request that may never have been made.
    ///
    /// # Errors
    ///
    /// [`DurableError::Ledger`] when there is no number to give out, and
    /// [`DurableError::Checkpoint`] when the reservation could not be recorded.
    pub async fn reserve_invocation(&self) -> Result<Sequence, DurableError> {
        let sequence = self.ledger.ledger().reserve_invocation()?;
        if let Err(error) = self.persist_required().await {
            self.ledger
                .ledger()
                .finish_invocation(sequence, Duration::ZERO, DeliveryOutcome::Unbilled);
            return Err(error.into());
        }
        Ok(sequence)
    }

    /// Hands an invocation number back and writes down what became of it.
    pub async fn finish_invocation(&self, sequence: Sequence, duration: Duration, outcome: DeliveryOutcome) {
        self.ledger.ledger().finish_invocation(sequence, duration, outcome);
        self.persist_best_effort().await;
        self.flush().await;
    }

    /// Hands an invocation number back along with the generation it produced.
    ///
    /// A generation the ledger cannot take is not an error to the caller: the
    /// request happened and was answered, and the only thing left to do about it
    /// is to record that the account is no longer whole and get that fact onto
    /// disk.
    pub async fn finish_observed_invocation(
        &self,
        sequence: Sequence,
        duration: Duration,
        outcome: DeliveryOutcome,
        id: &GenerationId,
        origin: &GatewayOrigin,
        team: Option<&TeamName>,
    ) {
        let observed = {
            let mut ledger = self.ledger.ledger();
            let observed = ledger.finish_observed_invocation(sequence, duration, outcome, id, origin, team);
            if observed.is_err() {
                ledger.mark_billing_incomplete();
            }
            observed
        };
        self.persist_best_effort().await;
        if let Err(error) = observed {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage generation checkpointed incomplete reason={error}"
            );
            self.flush().await;
        }
    }

    /// Takes the account of one generation, once it is safe to lose the memory.
    ///
    /// The fact goes to the profile first. If the profile has it, the cost is
    /// counted here too and the backlog copy is spent. If it does not, the fact
    /// is staged and the generation stays outstanding, so a crash leaves the
    /// pending list pointing at a cost that can still be fetched again. That is
    /// also what happens when there is no profile to tell, which is why a
    /// session configured that way shows the generation as pending rather than
    /// as free.
    ///
    /// # Errors
    ///
    /// [`DurableError::Ledger`] when the record is not one a report could print
    /// or the ledger has no room to stage it, and
    /// [`DurableError::RecoveryUnavailable`] when the staged fact could not be
    /// written down, which is the one case where the cost is neither counted nor
    /// recoverable.
    pub async fn apply_generation(&self, record: &GenerationRecord) -> Result<(), DurableError> {
        if !is_reportable(record) {
            return Err(LedgerError::InvalidRecord.into());
        }

        let published = match self.publisher {
            Some(publisher) => publisher.publish_fact(record).await == PublicationResult::Durable,
            None => false,
        };

        if !published {
            let staged = self.ledger.ledger().stage_publication_backlog(record);
            if let Err(error) = staged {
                self.flush().await;
                return Err(error.into());
            }
            if !self.persist_best_effort().await {
                self.flush().await;
                return Err(DurableError::RecoveryUnavailable);
            }
            self.flush().await;
            return Ok(());
        }

        let settled = self.ledger.ledger().settle_published_generation(record);
        if let Err(error) = settled {
            self.flush().await;
            return Err(error.into());
        }
        self.persist_best_effort().await;
        Ok(())
    }

    /// Writes the account down, and stops claiming a whole one if it cannot.
    async fn persist_best_effort(&self) -> bool {
        let snapshot = self.ledger.ledger().snapshot();
        match self.checkpoints.persist(&snapshot).await {
            Ok(()) => {
                self.ledger.ledger().mark_clean(&snapshot);
                true
            }
            Err(error) => {
                self.ledger.ledger().mark_billing_incomplete();
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage checkpoint unavailable; billing marked incomplete reason={error}"
                );
                false
            }
        }
    }

    /// Writes the account down, and reports a failure rather than absorbing it.
    async fn persist_required(&self) -> Result<(), CheckpointError> {
        let snapshot = self.ledger.ledger().snapshot();
        self.checkpoints.persist(&snapshot).await?;
        self.ledger.ledger().mark_clean(&snapshot);
        Ok(())
    }

    /// Offers the profile whatever the session is holding for it.
    async fn flush(&self) {
        if let Some(publisher) = self.publisher {
            let _ = publisher.flush().await;
        }
    }
}

impl std::fmt::Debug for DurableLedger<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableLedger")
            .field("publishing", &self.publisher.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
