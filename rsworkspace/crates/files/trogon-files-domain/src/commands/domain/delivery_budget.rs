use std::num::NonZeroU32;
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::constants::MAX_DELIVERY_BUDGET;

/// How long a started attempt may stay open before the sweeper may abandon it
/// (ADR#0108, section 6). `FileImportAttemptStarted` records
/// `attempt_deadline = started_at + budget`.
///
/// The budget must cover every delivery the worker's consumer can still make
/// once a delivery has started the attempt, so that a worker inside its budget
/// is never abandoned. [`DeliveryBudget::derive`] bounds that from the consumer
/// settings:
///
/// ```text
/// budget = sum of the redelivery backoffs
///        + max_deliver * ack_wait
///        + margin
/// ```
///
/// - Each of the `max_deliver` deliveries can hold the message for at most
///   `ack_wait` before the server redelivers it, so `max_deliver * ack_wait`
///   bounds the time spent inside deliveries. `ack_wait` must therefore be at
///   least the longest fetch plus the object write plus the record command.
/// - Between deliveries the message waits for a backoff. There are
///   `max_deliver - 1` redeliveries; when the consumer lists fewer backoffs
///   than that, JetStream repeats the last one, and an empty list means
///   redelivery is immediate after `ack_wait`.
/// - The margin absorbs clock skew between the worker and the sweeper and the
///   sweeper's scan interval.
///
/// The sum deliberately counts both a full `ack_wait` and a full backoff for
/// every redelivery, so it is an upper bound whether a delivery timed out or
/// was negatively acknowledged with a delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeliveryBudget(Duration);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DeliveryBudgetError {
    #[error("delivery budget must be greater than zero")]
    Zero,
    #[error("ack_wait must be greater than zero")]
    ZeroAckWait,
    #[error("delivery budget overflows")]
    Overflow,
    #[error("delivery budget of {budget:?} exceeds the {max:?} cap")]
    ExceedsMax { budget: Duration, max: Duration },
}

impl DeliveryBudget {
    /// Accepts a budget already derived elsewhere, such as one carried by a
    /// `StartFileImportAttempt` command. A budget over
    /// [`MAX_DELIVERY_BUDGET`] is refused.
    pub fn new(budget: Duration) -> Result<Self, DeliveryBudgetError> {
        if budget.is_zero() {
            return Err(DeliveryBudgetError::Zero);
        }
        if budget > MAX_DELIVERY_BUDGET {
            return Err(DeliveryBudgetError::ExceedsMax {
                budget,
                max: MAX_DELIVERY_BUDGET,
            });
        }
        Ok(Self(budget))
    }

    /// Derives the budget from the worker consumer's settings; see the type
    /// documentation for the formula and why it is an upper bound.
    pub fn derive(
        redelivery_backoffs: &[Duration],
        max_deliver: NonZeroU32,
        ack_wait: Duration,
        margin: Duration,
    ) -> Result<Self, DeliveryBudgetError> {
        if ack_wait.is_zero() {
            return Err(DeliveryBudgetError::ZeroAckWait);
        }
        let redeliveries = max_deliver.get() - 1;
        let mut backoffs = Duration::ZERO;
        for index in 0..redeliveries {
            let backoff = redelivery_backoffs
                .get(index as usize)
                .or(redelivery_backoffs.last())
                .copied()
                .unwrap_or(Duration::ZERO);
            backoffs = backoffs.checked_add(backoff).ok_or(DeliveryBudgetError::Overflow)?;
        }
        let deliveries = ack_wait
            .checked_mul(max_deliver.get())
            .ok_or(DeliveryBudgetError::Overflow)?;
        let budget = backoffs
            .checked_add(deliveries)
            .and_then(|budget| budget.checked_add(margin))
            .ok_or(DeliveryBudgetError::Overflow)?;
        Self::new(budget)
    }

    pub const fn as_duration(self) -> Duration {
        self.0
    }

    /// The deadline of an attempt started at `started_at`.
    pub fn deadline_from(self, started_at: DateTime<Utc>) -> Result<DateTime<Utc>, DeliveryBudgetError> {
        let budget = chrono::Duration::from_std(self.0).map_err(|_| DeliveryBudgetError::Overflow)?;
        started_at
            .checked_add_signed(budget)
            .ok_or(DeliveryBudgetError::Overflow)
    }
}

#[cfg(test)]
mod tests;
