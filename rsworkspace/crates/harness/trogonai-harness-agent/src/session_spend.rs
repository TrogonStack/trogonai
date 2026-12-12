//! What one session has spent in tokens across all its turns, for its
//! `max_session_tokens` ceiling.

use std::sync::atomic::{AtomicU64, Ordering};

use trogonai_harness_session::reply_usage::ReplyUsageState;
use trogonai_harness_types::ProviderUsage;

/// The tokens one session has spent across all its turns.
///
/// The turn loop adds each reply it accepts; the surface adds the model calls
/// a tool makes on the session's behalf.
#[derive(Debug, Default)]
pub struct SessionTokens {
    spent: AtomicU64,
}

impl SessionTokens {
    /// A tally starting from what the session already spent before this process saw it.
    #[must_use]
    pub const fn starting_at(spent: u64) -> Self {
        Self {
            spent: AtomicU64::new(spent),
        }
    }

    /// A tally starting from every reply a reloaded or resumed session persisted.
    ///
    /// Tool spend is not persisted per reply, so a tool's own model calls from
    /// an earlier process are not part of the starting total.
    #[must_use]
    pub fn from_persisted(replies: &ReplyUsageState) -> Self {
        Self::starting_at(counted_tokens(replies.total()))
    }

    /// Tokens counted so far.
    #[must_use]
    pub fn spent(&self) -> u64 {
        self.spent.load(Ordering::Relaxed)
    }

    /// Counts one report.
    pub fn add(&self, usage: ProviderUsage) {
        let counted = counted_tokens(usage);
        // Only this tally's own total is ordered here, so relaxed is enough.
        let mut spent = self.spent.load(Ordering::Relaxed);
        while let Err(current) = self.spent.compare_exchange_weak(
            spent,
            spent.saturating_add(counted),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            spent = current;
        }
    }
}

/// The tokens a report counts: the input and output tokens the provider
/// reported, cached input included, since the runtime's input count holds it.
fn counted_tokens(usage: ProviderUsage) -> u64 {
    usage
        .input_tokens
        .unwrap_or(0)
        .saturating_add(usage.output_tokens.unwrap_or(0))
}

#[cfg(test)]
mod tests;
