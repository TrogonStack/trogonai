//! How much of the model's context window the session's last completion used.

use trogonai_harness_types::ProviderUsage;

/// The input and output tokens of the last completion that reported both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextUsed {
    input: u64,
    output: u64,
}

impl ContextUsed {
    /// Nothing reported yet.
    pub const NONE: Self = Self { input: 0, output: 0 };

    /// What a completion reporting `usage` leaves the session at.
    #[must_use]
    pub fn after(self, usage: ProviderUsage) -> Self {
        match (usage.input_tokens, usage.output_tokens) {
            (Some(input), Some(output)) => Self { input, output },
            _ => self,
        }
    }

    /// The input plus output tokens used, unless nothing has been reported.
    #[must_use]
    pub const fn reported(self) -> Option<u64> {
        match self.input.saturating_add(self.output) {
            0 => None,
            used => Some(used),
        }
    }

    /// The input tokens alone of that same completion, which is what its
    /// request took of the window, unless nothing has been reported.
    #[must_use]
    pub const fn input(self) -> Option<u64> {
        match self.reported() {
            Some(_) => Some(self.input),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests;
