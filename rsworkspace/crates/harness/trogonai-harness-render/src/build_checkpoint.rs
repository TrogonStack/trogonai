//! Bounded work checkpoints for interruptible render building.

use thiserror::Error;

mod constants;
use constants::WORK_QUOTA;

/// The input callback reported that work should stop.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum BuildCheckpointError {
    /// Input is pending and the caller should stop the current build.
    #[error("input is pending")]
    InputPending,
}

/// Tracks bounded rendering work and polls a typed input callback at quota boundaries.
pub struct BuildCheckpoint<F> {
    input_pending: F,
    remaining: usize,
}

impl<F> BuildCheckpoint<F>
where
    F: FnMut() -> bool,
{
    /// Creates a checkpoint with a full work quota.
    pub fn init(input_pending: F) -> Self {
        Self {
            input_pending,
            remaining: WORK_QUOTA,
        }
    }

    fn tick(&mut self) -> Result<(), BuildCheckpointError> {
        self.consume(1)
    }

    fn consume(&mut self, units: usize) -> Result<(), BuildCheckpointError> {
        if units < self.remaining {
            self.remaining -= units;
            return Ok(());
        }
        let overflow = units - self.remaining;
        let used_in_next_quota = overflow % WORK_QUOTA;
        self.remaining = if used_in_next_quota == 0 {
            WORK_QUOTA
        } else {
            WORK_QUOTA - used_in_next_quota
        };
        self.poll()
    }

    fn poll(&mut self) -> Result<(), BuildCheckpointError> {
        if (self.input_pending)() {
            return Err(BuildCheckpointError::InputPending);
        }
        Ok(())
    }
}

/// Consumes one unit of work when a checkpoint is active.
pub fn tick<F>(checkpoint: Option<&mut BuildCheckpoint<F>>) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    if let Some(active) = checkpoint {
        active.tick()?;
    }
    Ok(())
}

/// Consumes work when a checkpoint is active.
pub fn consume<F>(checkpoint: Option<&mut BuildCheckpoint<F>>, units: usize) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    if let Some(active) = checkpoint {
        active.consume(units)?;
    }
    Ok(())
}

/// Polls input when a checkpoint is active.
pub fn poll<F>(checkpoint: Option<&mut BuildCheckpoint<F>>) -> Result<(), BuildCheckpointError>
where
    F: FnMut() -> bool,
{
    if let Some(active) = checkpoint {
        active.poll()?;
    }
    Ok(())
}

/// Finishes a build that ran without a checkpoint.
pub(crate) trait Uninterrupted<T> {
    /// Returns what the build produced.
    ///
    /// Only a checkpoint can report pending input, so a build given none always finishes.
    fn uninterrupted(self) -> T;
}

impl<T> Uninterrupted<T> for Result<T, BuildCheckpointError> {
    #[expect(
        clippy::expect_used,
        reason = "only a checkpoint can report pending input, and this build ran without one"
    )]
    fn uninterrupted(self) -> T {
        self.expect("no checkpoint can report pending input")
    }
}

#[cfg(test)]
mod tests;
