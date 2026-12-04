//! How many children of one root session may run a turn at the same time.

use std::num::NonZeroUsize;

mod constants;
pub use constants::DEFAULT_RUNNING_SUBAGENTS;

/// A cap on the children of one root session that are running a turn at once.
///
/// Distinct from [`crate::MaxAgentSteps`] although it is written the same way,
/// because a step count and a number of sessions must not be handed to each
/// other's checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MaxRunningSubagents {
    /// Any number of children may run at once.
    Unbounded,
    /// At most this many children may run at once.
    UpTo(NonZeroUsize),
}

impl Default for MaxRunningSubagents {
    fn default() -> Self {
        DEFAULT_RUNNING_SUBAGENTS
    }
}

impl MaxRunningSubagents {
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

    /// Whether one more child may start while `running` already are.
    #[must_use]
    pub const fn admits_another(self, running: usize) -> bool {
        match self {
            Self::Unbounded => true,
            Self::UpTo(limit) => running < limit.get(),
        }
    }
}

#[cfg(test)]
mod tests;
