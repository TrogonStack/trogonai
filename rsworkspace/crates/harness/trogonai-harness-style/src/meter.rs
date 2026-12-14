//! One line per model call: how big the context was and what the run has used so far.

use std::fmt;
use std::time::{Duration, SystemTime};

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

/// Running totals for the completed steps of one session.
///
/// Tokens and cost come from [`ProviderUsage`] as the provider reported them. Elapsed time is
/// measured from the first completed step's request, not from each call on its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StepMeter {
    steps: u64,
    input_tokens: u64,
    cached_tokens: u64,
    cached_reported: bool,
    output_tokens: u64,
    spend: Spend,
    started_at: Option<SystemTime>,
}

impl Default for StepMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl StepMeter {
    /// A meter that has seen no completed steps.
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            steps: 0,
            input_tokens: 0,
            cached_tokens: 0,
            cached_reported: false,
            output_tokens: 0,
            spend: Spend::Charged(0),
            started_at: None,
        }
    }

    /// Remembers when the session's first answered request went out.
    pub(crate) fn note_start(&mut self, started_at: SystemTime) {
        if self.started_at.is_none() {
            self.started_at = Some(started_at);
        }
    }

    /// Adds one completed step and returns the status the next request can carry.
    pub(crate) fn record(
        &mut self,
        usage: &ProviderUsage,
        context_window: Option<u32>,
        started_at: SystemTime,
        now: SystemTime,
    ) -> StepStatus {
        self.note_start(started_at);
        self.steps = self.steps.saturating_add(1);
        self.input_tokens = self.input_tokens.saturating_add(usage.input_tokens.unwrap_or(0));
        if let Some(cached) = usage.cache_read_tokens {
            self.cached_tokens = self.cached_tokens.saturating_add(cached);
            self.cached_reported = true;
        }
        self.output_tokens = self.output_tokens.saturating_add(usage.output_tokens.unwrap_or(0));
        self.spend = match (self.spend, usage.charged_micros) {
            (Spend::Charged(so_far), Some(charged)) => Spend::Charged(so_far.saturating_add(charged)),
            (Spend::Charged(_) | Spend::Unknown, None) | (Spend::Unknown, Some(_)) => Spend::Unknown,
        };
        let origin = self.started_at.unwrap_or(started_at);
        StepStatus {
            step: self.steps,
            context_tokens: usage.input_tokens,
            context_window,
            input_tokens: self.input_tokens,
            cached_tokens: self.cached_reported.then_some(self.cached_tokens),
            output_tokens: self.output_tokens,
            cost_micros: match self.spend {
                Spend::Charged(micros) => Some(micros),
                Spend::Unknown => None,
            },
            elapsed: now.duration_since(origin).unwrap_or_default(),
        }
    }
}

/// What one completed step reports to the model.
///
/// Written as `[step 1] context 1200 tokens, in 1200, cached 200, out 30, 0.0 min`. A known
/// window is named as `context 1200 of 200000 tokens`. Cached tokens are left out until a
/// call reports them, and an unknown cost is left out. Minutes are rounded to one decimal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StepStatus {
    /// Which completed step this was, counting from one.
    pub(crate) step: u64,
    /// The prompt tokens the provider counted for this step's call.
    pub(crate) context_tokens: Option<u64>,
    /// The model's context window, when the catalog names one.
    pub(crate) context_window: Option<u32>,
    /// Prompt tokens across every completed step so far.
    pub(crate) input_tokens: u64,
    /// Cached prompt tokens across every completed step that reported them.
    pub(crate) cached_tokens: Option<u64>,
    /// Generated tokens across every completed step so far.
    pub(crate) output_tokens: u64,
    /// What every completed step so far was charged, in millionths of a US dollar.
    pub(crate) cost_micros: Option<u64>,
    /// How long the session has been running since its first answered request.
    pub(crate) elapsed: Duration,
}

impl fmt::Display for StepStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "[step {}] ", self.step)?;
        match (self.context_tokens, self.context_window) {
            (Some(tokens), Some(window)) => write!(formatter, "context {tokens} of {window} tokens")?,
            (Some(tokens), None) => write!(formatter, "context {tokens} tokens")?,
            (None, Some(window)) => write!(formatter, "context unknown of {window} tokens")?,
            (None, None) => write!(formatter, "context unknown")?,
        }
        write!(formatter, ", in {}", self.input_tokens)?;
        if let Some(cached) = self.cached_tokens {
            write!(formatter, ", cached {cached}")?;
        }
        write!(formatter, ", out {}", self.output_tokens)?;
        if let Some(micros) = self.cost_micros {
            write!(formatter, ", cost {}", dollars(micros))?;
        }
        write!(formatter, ", {}", minutes(self.elapsed))
    }
}

fn minutes(elapsed: Duration) -> String {
    format!("{:.1} min", elapsed.as_secs_f64() / 60.0)
}

#[cfg(test)]
mod tests;
