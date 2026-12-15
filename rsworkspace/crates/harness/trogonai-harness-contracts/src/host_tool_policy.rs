//! Conservative execution declarations for embedding-owned tools.

/// Maximum simultaneous calls admitted by a read group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ToolConcurrencyCapacity(std::num::NonZeroUsize);

impl ToolConcurrencyCapacity {
    /// Hard ceiling for an embedding's declared read capacity.
    pub const MAX: usize = 64;

    /// One call at a time.
    pub const SERIAL: Self = Self(std::num::NonZeroUsize::MIN);

    /// Validates a nonzero capacity within the broker's hard ceiling.
    pub fn new(value: usize) -> Result<Self, InvalidToolConcurrencyCapacityError> {
        if value > Self::MAX {
            return Err(InvalidToolConcurrencyCapacityError);
        }
        std::num::NonZeroUsize::new(value)
            .map(Self)
            .ok_or(InvalidToolConcurrencyCapacityError)
    }

    /// Maximum active calls.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

impl Default for ToolConcurrencyCapacity {
    fn default() -> Self {
        // Eight active calls.
        Self(std::num::NonZeroUsize::MIN.saturating_add(7))
    }
}

/// A capacity was zero or exceeded the broker's ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("tool concurrency capacity must be 1..=64")]
pub struct InvalidToolConcurrencyCapacityError;

/// Effects the embedding promises a tool can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostToolEffect {
    /// Unclassified calls fence every later call.
    #[default]
    Unknown,
    /// Calls observe state without modifying it.
    ReadOnly,
    /// Calls can modify state and fence every later call.
    Write,
}

/// Whether admitted calls may share a read group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostToolConcurrency {
    /// Calls execute one at a time.
    #[default]
    Serial,
    /// Independent reads share a group within this capacity.
    BoundedRead(ToolConcurrencyCapacity),
}

impl HostToolConcurrency {
    /// What the host schedules for a tool that declares no concurrency:
    /// read-only calls that are safe to repeat share a read group at the
    /// host's default capacity, and every other call runs alone.
    #[must_use]
    pub fn host_default(effect: HostToolEffect, replay: HostToolReplayPolicy) -> Self {
        match (effect, replay) {
            (HostToolEffect::ReadOnly, HostToolReplayPolicy::Idempotent) => {
                Self::BoundedRead(ToolConcurrencyCapacity::default())
            }
            _ => Self::Serial,
        }
    }
}

/// Whether the same admitted call identity may execute again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostToolReplayPolicy {
    /// A started call must be inspected before another execution is requested.
    /// An explicit rerun of a possibly executed call is refused.
    #[default]
    Never,
    /// The embedding promises repeating identical input is safe.
    Idempotent,
}

/// Validated effects, scheduling, and reexecution policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HostToolExecutionPolicy {
    effect: HostToolEffect,
    concurrency: HostToolConcurrency,
    replay: HostToolReplayPolicy,
}

impl HostToolExecutionPolicy {
    /// Rejects concurrent calls whose effects are not explicitly read-only.
    pub fn new(
        effect: HostToolEffect,
        concurrency: HostToolConcurrency,
        replay: HostToolReplayPolicy,
    ) -> Result<Self, InvalidHostToolExecutionPolicyError> {
        if matches!(concurrency, HostToolConcurrency::BoundedRead(_)) && effect != HostToolEffect::ReadOnly {
            return Err(InvalidHostToolExecutionPolicyError);
        }
        Ok(Self {
            effect,
            concurrency,
            replay,
        })
    }

    /// Declared effects.
    #[must_use]
    pub const fn effect(self) -> HostToolEffect {
        self.effect
    }

    /// Declared scheduling.
    #[must_use]
    pub const fn concurrency(self) -> HostToolConcurrency {
        self.concurrency
    }

    /// Declared reexecution safety. This does not request automatic retries.
    #[must_use]
    pub const fn replay(self) -> HostToolReplayPolicy {
        self.replay
    }
}

/// Only explicitly read-only effects may opt into concurrent execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("bounded host concurrency requires read-only effects")]
pub struct InvalidHostToolExecutionPolicyError;

#[cfg(test)]
mod tests;
