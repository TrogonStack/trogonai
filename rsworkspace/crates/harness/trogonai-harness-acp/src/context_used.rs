//! How much of the model's context window the session's last completion used.

use trogonai_harness_types::ProviderUsage;

/// The input plus output tokens of the last completion that reported both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextUsed(u64);

impl ContextUsed {
    /// Nothing reported yet.
    pub const NONE: Self = Self(0);

    /// What a completion reporting `usage` leaves the session at.
    #[must_use]
    pub fn after(self, usage: ProviderUsage) -> Self {
        match (usage.input_tokens, usage.output_tokens) {
            (Some(input), Some(output)) => Self(input.saturating_add(output)),
            _ => self,
        }
    }

    /// The tokens used, unless nothing has been reported.
    #[must_use]
    pub const fn reported(self) -> Option<u64> {
        match self.0 {
            0 => None,
            used => Some(used),
        }
    }
}

#[cfg(test)]
mod tests;
