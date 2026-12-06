//! Telling the local profile what a session spent, before the session ends.
//!
//! The hard part is the gap between the two. A generation becomes known in
//! three steps that can be interrupted at any point, so a fact can be published
//! and not yet counted, counted and not yet published, or published to a profile
//! that never wrote it down. What resolves all three is that the profile sink is
//! required to be idempotent, and that a fact the sink has not confirmed is kept
//! in the ledger's own backlog until it has. Publishing twice is therefore safe
//! and losing a publication is not, which is why every path here would rather
//! send a fact again than drop it.
//!
//! Nothing is skipped quietly. A publication that fails leaves the fact staged
//! and the ledger dirty; a fact the totals then refuse is an incident, and the
//! session stops claiming a total it cannot stand behind.

use std::cell::RefCell;

use async_trait::async_trait;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::GenerationRecord;

use super::TRACE_SCOPE;
use crate::report::{Incident, PendingMarker, ProfileEvent, is_reportable};
use crate::session::ledger::{Ledger, LedgerError};

/// Why the profile ledger did not take an event.
///
/// One reason rather than several on purpose: the caller does the same thing
/// whatever went wrong, which is to keep the fact and offer it again. The text
/// is carried so a trace can say which store refused and why, since that is the
/// only place a person will ever see it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the profile ledger did not accept the event: {reason}")]
pub struct PublishError {
    /// What the store said.
    pub reason: String,
}

impl PublishError {
    /// A refusal, in whatever terms the store put it.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

/// Whoever can write a session's spending into the local profile.
///
/// An implementor returns only once the event is durably held or recognised as
/// one it already has. Returning early is what turns a crash into a hole in the
/// profile, and returning an error for an event already stored is what turns a
/// retry into a double count.
#[async_trait]
pub trait ProfilePublisher: Send + Sync {
    /// Hands one event to the profile.
    ///
    /// # Errors
    ///
    /// [`PublishError`] when the event is not durably held, which leaves the
    /// caller free to offer it again.
    async fn publish(&self, event: &ProfileEvent) -> Result<(), PublishError>;
}

/// Everything the profile ledger is owed at one moment.
///
/// Taken from the session ledger under a borrow and published outside it, so
/// what is sent is a still of the account rather than the account itself.
#[derive(Debug, Clone, PartialEq)]
pub struct PublicationBatch {
    /// Generations whose identity is known and whose cost is not.
    pub pending: Vec<PendingMarker>,
    /// Moments the session lost its account of itself.
    pub incidents: Vec<Incident>,
    /// Facts a publication has not been confirmed for.
    pub facts: Vec<GenerationRecord>,
    /// Whether taking the batch changed the ledger.
    pub checkpoint_changed: bool,
}

/// What one publication settled.
///
/// Here that case is the absence of a [`Publisher`], so it cannot be confused with a store that
/// was asked and refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationResult {
    /// The profile holds the fact.
    Durable,
    /// The profile does not, and the fact is the session's problem again.
    Failed,
}

/// What the caller still owes after a flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushOutcome {
    /// Whether the ledger changed in a way worth writing to storage.
    ///
    /// A flush that published nothing and stamped nothing leaves the ledger
    /// exactly as it found it, and a checkpoint written for it would be a write
    /// per flush for a session that is idle.
    pub checkpoint_owed: bool,
}

/// Hands a session's spending to the local profile.
pub struct Publisher<'a> {
    ledger: &'a RefCell<Ledger>,
    sink: &'a dyn ProfilePublisher,
    tracer: Tracer,
}

impl<'a> Publisher<'a> {
    /// Builds a publisher that offers `ledger`'s facts to `sink`.
    #[must_use]
    pub fn new(ledger: &'a RefCell<Ledger>, sink: &'a dyn ProfilePublisher) -> Self {
        Self {
            ledger,
            sink,
            tracer: Tracer::disabled(),
        }
    }

    /// Reports what each publication settled.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Offers one generation's fact to the profile.
    ///
    /// The ledger is not touched either way. What to do about a refusal is the
    /// caller's decision, because only the caller knows whether the fact can be
    /// staged for a later attempt or has to be counted now and lost.
    pub async fn publish_fact(&self, record: &GenerationRecord) -> PublicationResult {
        match self.sink.publish(&ProfileEvent::Generation(record.clone())).await {
            Ok(()) => PublicationResult::Durable,
            Err(error) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage profile publication failed id={} reason={error}",
                    record.id.as_str()
                );
                PublicationResult::Failed
            }
        }
    }

    /// Takes the account of one generation, telling the profile about it first.
    ///
    /// This is the shape a session takes when it has a profile to report to but
    /// nowhere durable to write itself down. The cost is counted either way,
    /// because there is no checkpoint that could make holding it back
    /// recoverable; a fact the profile would not take is kept in the backlog so
    /// a later flush can offer it again.
    ///
    /// # Errors
    ///
    /// [`LedgerError`] when the record is not one a report could print, when
    /// there is no room to hold the fact, or when a total stops fitting.
    pub async fn apply_generation(&self, record: &GenerationRecord) -> Result<(), LedgerError> {
        if !is_reportable(record) {
            return Err(LedgerError::InvalidRecord);
        }
        let durable = self.publish_fact(record).await == PublicationResult::Durable;

        if !durable {
            let staged = self.ledger.borrow_mut().stage_publication_backlog(record);
            if let Err(error) = staged {
                self.flush().await;
                return Err(error);
            }
        }

        let settled = {
            let mut ledger = self.ledger.borrow_mut();
            if durable {
                ledger.settle_published_generation(record)
            } else {
                ledger.apply_generation(record)
            }
        };
        if settled.is_err() || !durable {
            self.flush().await;
        }
        settled
    }

    /// Offers the profile everything the session is holding for it.
    ///
    /// The three kinds go in the order they can be acted on: markers first,
    /// because a profile that knows a generation is outstanding can say so even
    /// if nothing else arrives; then incidents, because a profile that knows the
    /// account is broken will not present a total as whole; then the facts
    /// themselves, which are the only ones that also settle the session's own
    /// totals.
    ///
    /// A refusal is never fatal here. Markers are re-sent by the next flush,
    /// incidents stay held until one is taken, and a fact stays staged. What
    /// does end a fact's life is the session's own totals refusing it after the
    /// profile took it: the cost is then lost, and the ledger says so.
    pub async fn flush(&self) -> FlushOutcome {
        let batch = self.ledger.borrow_mut().snapshot_profile_publications();

        for marker in &batch.pending {
            if let Err(error) = self.sink.publish(&ProfileEvent::Pending(marker.clone())).await {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage profile pending publication failed id={} reason={error}",
                    marker.id.as_str()
                );
            }
        }

        let mut published_any = false;

        for incident in &batch.incidents {
            if let Err(error) = self.sink.publish(&ProfileEvent::Incident(*incident)).await {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage profile incident publication failed reason={error}"
                );
                continue;
            }
            self.ledger.borrow_mut().remove_incident(*incident);
            published_any = true;
        }

        for fact in &batch.facts {
            if let Err(error) = self.sink.publish(&ProfileEvent::Generation(fact.clone())).await {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage profile backlog retry failed id={} reason={error}",
                    fact.id.as_str()
                );
                continue;
            }
            let mut ledger = self.ledger.borrow_mut();
            if let Err(error) = ledger.settle_published_generation(fact) {
                ledger.abandon_publication(fact);
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "usage profile backlog settlement failed id={} reason={error}",
                    fact.id.as_str()
                );
            }
            drop(ledger);
            published_any = true;
        }

        FlushOutcome {
            checkpoint_owed: batch.checkpoint_changed || published_any,
        }
    }

    /// Flushes on the way out, and says so when something is left behind.
    ///
    /// A session that exits still holding facts has spending the profile will
    /// never hear about, which is not something to fail on and not something to
    /// leave unsaid either.
    pub async fn flush_before_shutdown(&self) -> FlushOutcome {
        let outcome = self.flush().await;
        let left_behind = self.ledger.borrow_mut().publication_backlog().len();
        if left_behind > 0 {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "usage profile publication incomplete facts={left_behind}"
            );
        }
        outcome
    }
}

impl std::fmt::Debug for Publisher<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Publisher").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
