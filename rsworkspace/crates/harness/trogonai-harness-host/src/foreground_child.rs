//! Putting a freshly started child in charge of the terminal this process
//! already owns.
//!
//! [`wait`]: ForegroundChild::wait

use async_trait::async_trait;

use crate::process::Command;
use crate::process_lineage::ProcessId;

/// Why a child could not be started in a group of its own, handed the
/// terminal, signalled, or waited on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForegroundChildError {
    /// This host cannot start a process in a group of its own and hand it the
    /// terminal.
    #[error("this host cannot hand a child the terminal")]
    Unsupported,
    /// The host could have started the child, and did not.
    #[error("the foreground child could not be started: {0}")]
    SpawnFailed(String),
    /// The terminal could not be handed to the child's group.
    #[error("the terminal could not be handed to the child's group")]
    HandoffFailed,
    /// The child's group could not be signalled.
    #[error("the child's group could not be signalled")]
    SignalFailed,
    /// The child could not be waited on.
    #[error("the foreground child could not be waited on")]
    WaitFailed,
}

/// Which job-control stops [`ForegroundChild::wait`] treats as a race with the
/// terminal handoff, rather than as something to report and stop watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundRace {
    /// Only a stop asking to read from the terminal (`SIGTTIN`).
    ReadOnly,
    /// A stop asking to read from or write to the terminal (`SIGTTIN` or
    /// `SIGTTOU`).
    ReadOrWrite,
}

/// What a foreground child did when [`ForegroundChild::wait`] last looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundTerm {
    /// Exited with this code.
    Exited(i32),
    /// Killed by this signal.
    Signaled(i32),
    /// Ended in some other way the platform does not name.
    Unknown(i32),
}

/// Something that can start a command in a process group of its own, ready to
/// be handed the terminal.
#[async_trait]
pub trait ForegroundChildren: Send + Sync {
    /// Starts `command` in a new process group, with the terminal this
    /// process already has inherited into it.
    ///
    /// [`Command::stdin`] and [`Command::timeout`] are ignored: the child's
    /// standard streams are this process's own, not a pipe, and a foreground
    /// child runs until [`ForegroundChild::wait`] says it is done, not until a
    /// deadline.
    ///
    /// # Errors
    ///
    /// Returns [`ForegroundChildError::Unsupported`] on a host with no
    /// process groups to start one in, and
    /// [`ForegroundChildError::SpawnFailed`] when this host has them and
    /// still could not start `command`.
    async fn spawn(&self, command: Command) -> Result<Box<dyn ForegroundChild>, ForegroundChildError>;
}

/// A child running in a process group of its own, on its way to or already in
/// charge of this process's terminal.
#[async_trait]
pub trait ForegroundChild: Send {
    /// The number the machine knows this child by.
    fn pid(&self) -> ProcessId;

    /// Makes this child's group the terminal's foreground group.
    ///
    /// # Errors
    ///
    /// Returns [`ForegroundChildError::HandoffFailed`] when the terminal
    /// could not be handed over.
    async fn hand_terminal(&self) -> Result<(), ForegroundChildError>;

    /// Sends `SIGCONT` to this child's whole group.
    ///
    /// Needed once, right after [`Self::hand_terminal`] succeeds: a group
    /// that was reading from or writing to the terminal before it was made
    /// the foreground group is left stopped by the kernel, and nothing but a
    /// `SIGCONT` moves it again.
    ///
    /// # Errors
    ///
    /// Returns [`ForegroundChildError::SignalFailed`] when the group could
    /// not be signalled.
    async fn resume(&self) -> Result<(), ForegroundChildError>;

    /// Waits for this child to end, resuming it first if it stops on one of
    /// `race`'s signals rather than reporting that as the end of the run.
    ///
    /// # Errors
    ///
    /// Returns [`ForegroundChildError::WaitFailed`] when the child could not
    /// be waited on, or when resuming it after a race failed.
    async fn wait(&mut self, race: ForegroundRace) -> Result<ForegroundTerm, ForegroundChildError>;

    /// Checks whether this child has ended, without blocking to find out.
    ///
    /// Returns `Ok(None)` while the child is still running, the same way
    /// [`std::process::Child::try_wait`] does for an ordinary child, so a
    /// caller can interleave this with polling something else instead of
    /// committing to [`Self::wait`]'s indefinite block. A job-control stop is
    /// not reported here: only a real exit or signal ends the poll, which is
    /// what lets `runLauncher`'s outer loop call this between rounds of
    /// `accept(within)` on its control listener without racing the terminal
    /// handoff's own stop-and-resume.
    ///
    /// # Errors
    ///
    /// Returns [`ForegroundChildError::WaitFailed`] when the child could not
    /// be checked.
    async fn try_wait(&mut self) -> Result<Option<ForegroundTerm>, ForegroundChildError>;

    /// Ends this child's whole group outright and reaps it.
    ///
    /// Best effort: a group that could not be reached is not reported, the
    /// same way [`crate::attached_process::AttachedProcess::terminate`]
    /// promises only that the child is on its way out.
    async fn terminate(&mut self);
}

/// A foreground-child seam for hosts with no process groups to hand the
/// terminal to.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoForegroundChildren;

#[async_trait]
impl ForegroundChildren for NoForegroundChildren {
    async fn spawn(&self, _command: Command) -> Result<Box<dyn ForegroundChild>, ForegroundChildError> {
        Err(ForegroundChildError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_process_groups_says_so_rather_than_failing_obscurely() {
        let spawned = futures_executor::block_on(NoForegroundChildren.spawn(Command::new("zsh")));
        assert_eq!(spawned.err(), Some(ForegroundChildError::Unsupported));
    }
}
