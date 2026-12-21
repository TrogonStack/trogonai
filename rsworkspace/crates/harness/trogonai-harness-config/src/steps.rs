//! How many turns an agent may take before it has to stop.

use std::num::NonZeroUsize;

mod constants;
pub use constants::{DEFAULT_HEADLESS_STEPS, DEFAULT_SUBAGENT_STEPS};

/// A cap on the steps one agent run may take.
///
/// Here the two cases are the type, so a caller cannot compare against a cap that is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum MaxAgentSteps {
    /// The run stops when the work is done and not before.
    #[default]
    Unbounded,
    /// The run stops after this many steps.
    UpTo(NonZeroUsize),
}

impl MaxAgentSteps {
    /// The cap a count means, where zero means no cap at all.
    #[must_use]
    pub const fn from_count(count: usize) -> Self {
        match NonZeroUsize::new(count) {
            Some(limit) => Self::UpTo(limit),
            None => Self::Unbounded,
        }
    }

    /// The count this cap is written as, which is zero when there is no cap.
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Unbounded => 0,
            Self::UpTo(limit) => limit.get(),
        }
    }

    /// The cap a person typed, ignoring surrounding blanks.
    ///
    /// Nothing at all, blanks alone, and text that is not a count all mean the
    /// person did not say, which is not the same as saying zero.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }
        trimmed.parse::<usize>().ok().map(Self::from_count)
    }

    /// Whether a run that has taken `completed_steps` steps may take another.
    #[must_use]
    pub const fn allows_step(self, completed_steps: usize) -> bool {
        match self {
            Self::Unbounded => true,
            Self::UpTo(limit) => completed_steps < limit.get(),
        }
    }

    /// The tighter of two caps, where no cap at all is the loosest there is.
    ///
    /// A child session runs under its parent's cap and its own, and neither is
    /// allowed to lift the other.
    #[must_use]
    pub fn tighter(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded, cap) | (cap, Self::Unbounded) => cap,
            (Self::UpTo(left), Self::UpTo(right)) => Self::UpTo(left.min(right)),
        }
    }

    /// The cap in force, in the order the three ways of setting one outrank
    /// each other.
    ///
    /// An override from the process environment wins because it is the one a
    /// person set for this run; a configured cap wins over the compiled default
    /// because it is the one they set for every run. An override that does not
    /// parse is not an override, so it does not silently unbind the run.
    #[must_use]
    pub fn resolve(configured: Option<Self>, compiled_default: Self, process_override: Option<&str>) -> Self {
        process_override
            .and_then(Self::parse)
            .or(configured)
            .unwrap_or(compiled_default)
    }
}

#[cfg(test)]
mod tests;
