//! The seam an automatic permission review arrives through.

use async_trait::async_trait;

use crate::classification::{ReviewRequest, Verdict};

mod constants;
pub use constants::REVIEW_TIMEOUT;

/// Host-owned timing capabilities used to bound a permission review.
#[derive(Clone)]
pub struct ReviewTiming {
    /// Monotonic time on the host that runs the review.
    pub clock: std::sync::Arc<dyn trogonai_harness_host::Clock>,
    /// Wakes a pending review when its budget expires.
    pub timer: std::sync::Arc<dyn trogonai_harness_host::Timer>,
}

impl ReviewTiming {
    /// Couples the host clock with its timer.
    #[must_use]
    pub fn new(
        clock: std::sync::Arc<dyn trogonai_harness_host::Clock>,
        timer: std::sync::Arc<dyn trogonai_harness_host::Timer>,
    ) -> Self {
        Self { clock, timer }
    }
}

/// Answers one permission question about one tool call.
#[async_trait]
pub trait AutomaticReviewer: Send + Sync {
    /// Reviews one escalated call, or declines to answer.
    async fn review<'a>(&self, request: &ReviewRequest<'a>) -> Option<Verdict>;
}

#[cfg(test)]
mod tests;
