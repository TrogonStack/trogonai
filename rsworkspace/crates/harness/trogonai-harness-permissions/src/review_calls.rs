//! Where the model calls an automatic review makes are written down.
//!
//! One reviewer serves every turn on a connection, so it cannot hold the turn
//! its calls belong to. The turn hands that in with each request instead, the
//! way it hands in the call under review, and a review that is sent nowhere
//! anyone reads back is simply not recorded.

use std::num::NonZeroU32;
use std::time::SystemTime;

use trogonai_harness_contracts::provider::ProviderError;
use trogonai_harness_types::ModelId;
use trogonai_harness_types::completion::ProviderCompletion;

/// How one request a review sent came out.
#[derive(Debug, Clone, Copy)]
pub enum ReviewCallOutcome<'a> {
    /// The model answered, whether or not the answer could be read as a verdict.
    Answered(&'a ProviderCompletion),
    /// The provider refused or failed the request.
    Failed(&'a ProviderError),
    /// The review stopped waiting: its window closed or it was dropped.
    Abandoned,
}

/// One request a review sent to its model.
#[derive(Debug, Clone, Copy)]
pub struct ReviewCall<'a> {
    /// The model the review was put to.
    pub model: &'a ModelId,
    /// Which try of this one review it was; the first is 1.
    pub attempt: NonZeroU32,
    /// When the request went out.
    pub started_at: SystemTime,
    /// How it came out.
    pub outcome: ReviewCallOutcome<'a>,
}

/// Receives each request a review sends.
pub trait ReviewCallJournal: Send + Sync {
    /// Writes down one request.
    fn record(&self, call: ReviewCall<'_>);
}

/// The journal a turn's reviews are recorded in, if anything reads them back.
#[derive(Clone, Copy)]
pub struct ReviewCalls<'a>(Option<&'a dyn ReviewCallJournal>);

impl<'a> ReviewCalls<'a> {
    /// Records this turn's reviews in `journal`.
    #[must_use]
    pub const fn recorded_in(journal: &'a dyn ReviewCallJournal) -> Self {
        Self(Some(journal))
    }

    /// Records nothing.
    #[must_use]
    pub const fn unrecorded() -> Self {
        Self(None)
    }

    /// Writes down `call`, when anything is listening.
    pub fn record(self, call: ReviewCall<'_>) {
        if let Some(journal) = self.0 {
            journal.record(call);
        }
    }
}

impl std::fmt::Debug for ReviewCalls<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(if self.0.is_some() {
            "ReviewCalls(recorded)"
        } else {
            "ReviewCalls(unrecorded)"
        })
    }
}

/// Two are the same when they write to the same journal.
impl PartialEq for ReviewCalls<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (Some(left), Some(right)) => std::ptr::addr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
