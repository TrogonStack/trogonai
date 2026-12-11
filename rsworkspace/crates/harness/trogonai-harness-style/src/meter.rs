//! One line per model call: how big the context was and what the run has used so far.

use std::fmt;
use std::time::Duration;

use trogonai_harness_types::ProviderUsage;

use crate::duration_text::seconds;

/// Running totals across the calls of one run.
///
/// Tokens and cost come from [`ProviderUsage`] as the provider reported them;
/// the elapsed time is whatever the caller measured around the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meter {
    calls: u64,
    total_tokens: u64,
    spend: Spend,
}

/// What the calls so far cost, as far as the provider said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spend {
    /// Every call so far reported its charge; this is their sum.
    Charged(u64),
    /// Some call reported no charge.
    Unknown,
}

impl Default for Meter {
    fn default() -> Self {
        Self::new()
    }
}

impl Meter {
    /// A meter that has seen no calls.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            calls: 0,
            total_tokens: 0,
            spend: Spend::Charged(0),
        }
    }

    /// Adds one call and returns the line that reports it.
    ///
    /// The total counts prompt and generated tokens of every call so far. The
    /// cost stays known only while every call so far reported what it was
    /// charged; one call without a charge makes the total unknown from then on.
    pub fn record(&mut self, usage: &ProviderUsage, elapsed: Duration) -> MeterLine {
        self.calls = self.calls.saturating_add(1);
        let call_tokens = usage
            .input_tokens
            .unwrap_or(0)
            .saturating_add(usage.output_tokens.unwrap_or(0));
        self.total_tokens = self.total_tokens.saturating_add(call_tokens);
        self.spend = match (self.spend, usage.charged_micros) {
            (Spend::Charged(so_far), Some(charged)) => Spend::Charged(so_far.saturating_add(charged)),
            (Spend::Charged(_) | Spend::Unknown, None) | (Spend::Unknown, Some(_)) => Spend::Unknown,
        };
        MeterLine {
            call: self.calls,
            context_tokens: usage.input_tokens,
            total_tokens: self.total_tokens,
            cost_micros: match self.spend {
                Spend::Charged(micros) => Some(micros),
                Spend::Unknown => None,
            },
            elapsed,
        }
    }
}

/// What one call reports, ready to print.
///
/// Written as `[call 3] context 12345 tokens, total 45678 tokens, cost $0.0123, 4.20s`.
/// An unreported context reads `context unknown`, and an unknown cost is left
/// out. Dollars are rounded to four decimals and seconds to two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeterLine {
    /// Which call this was, counting from one.
    pub call: u64,
    /// The prompt tokens the provider counted for this call, cached or not.
    pub context_tokens: Option<u64>,
    /// Prompt and generated tokens across every call so far.
    pub total_tokens: u64,
    /// What every call so far was charged, in millionths of a US dollar.
    pub cost_micros: Option<u64>,
    /// How long this call took.
    pub elapsed: Duration,
}

impl fmt::Display for MeterLine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "[call {}] ", self.call)?;
        match self.context_tokens {
            Some(tokens) => write!(formatter, "context {tokens} tokens")?,
            None => write!(formatter, "context unknown")?,
        }
        write!(formatter, ", total {} tokens", self.total_tokens)?;
        if let Some(micros) = self.cost_micros {
            write!(formatter, ", cost {}", dollars(micros))?;
        }
        write!(formatter, ", {}", seconds(self.elapsed))
    }
}

fn dollars(micros: u64) -> String {
    let ten_thousandths = micros.saturating_add(50) / 100;
    format!("${}.{:04}", ten_thousandths / 10_000, ten_thousandths % 10_000)
}

#[cfg(test)]
mod tests;
