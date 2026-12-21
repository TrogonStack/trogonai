//! How the worker spaces redeliveries, and the delivery budget that follows
//! from it (ADR#0108, section 6).

use std::num::NonZeroU32;
use std::time::Duration;

use trogon_files_domain::domain::{DeliveryBudget, DeliveryBudgetError};

use crate::constants::{ACK_WAIT, BUDGET_MARGIN, MAX_DELIVER, REDELIVERY_BACKOFF};

/// Redelivery settings shared by the worker consumer, the worker's naks and
/// the budget every started attempt records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeliveryPolicy {
    backoffs: Vec<Duration>,
    max_deliver: NonZeroU32,
    ack_wait: Duration,
    margin: Duration,
    budget: DeliveryBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RedeliveryPolicyError {
    #[error("redelivery policy needs at least one backoff")]
    NoBackoff,
    #[error("redelivery backoffs must be greater than zero")]
    ZeroBackoff,
    #[error("max_deliver must be greater than zero")]
    ZeroMaxDeliver,
    #[error(transparent)]
    Budget(#[from] DeliveryBudgetError),
}

impl RedeliveryPolicy {
    pub fn new(
        backoffs: Vec<Duration>,
        max_deliver: u32,
        ack_wait: Duration,
        margin: Duration,
    ) -> Result<Self, RedeliveryPolicyError> {
        if backoffs.is_empty() {
            return Err(RedeliveryPolicyError::NoBackoff);
        }
        if backoffs.iter().any(Duration::is_zero) {
            return Err(RedeliveryPolicyError::ZeroBackoff);
        }
        let max_deliver = NonZeroU32::new(max_deliver).ok_or(RedeliveryPolicyError::ZeroMaxDeliver)?;
        let budget = DeliveryBudget::derive(&backoffs, max_deliver, ack_wait, margin)?;
        Ok(Self {
            backoffs,
            max_deliver,
            ack_wait,
            margin,
            budget,
        })
    }

    /// The v1 policy: backoffs of 10, 30, 60 and 120 seconds, five deliveries,
    /// a 60 second ack wait and a 60 second margin, for a 580 second budget.
    pub fn v1() -> Result<Self, RedeliveryPolicyError> {
        Self::new(REDELIVERY_BACKOFF.to_vec(), MAX_DELIVER, ACK_WAIT, BUDGET_MARGIN)
    }

    pub fn backoffs(&self) -> &[Duration] {
        &self.backoffs
    }

    pub const fn max_deliver(&self) -> NonZeroU32 {
        self.max_deliver
    }

    pub const fn ack_wait(&self) -> Duration {
        self.ack_wait
    }

    pub const fn margin(&self) -> Duration {
        self.margin
    }

    pub const fn budget(&self) -> DeliveryBudget {
        self.budget
    }

    /// The backoff after delivery number `delivered` (counting from one).
    pub fn backoff_after(&self, delivered: u64) -> Duration {
        let index = usize::try_from(delivered.saturating_sub(1)).unwrap_or(usize::MAX);
        self.backoffs
            .get(index)
            .or(self.backoffs.last())
            .copied()
            .unwrap_or(self.ack_wait)
    }

    /// How long to wait before redelivering after delivery `delivered`. A
    /// caller's hint may shorten the wait, never lengthen it, so the budget
    /// still bounds every attempt.
    pub fn nak_delay(&self, delivered: u64, hint: Option<Duration>) -> Duration {
        let backoff = self.backoff_after(delivered);
        hint.map_or(backoff, |hint| hint.min(backoff))
    }

    pub fn is_last_delivery(&self, delivered: u64) -> bool {
        delivered >= u64::from(self.max_deliver.get())
    }
}

#[cfg(test)]
mod tests;
