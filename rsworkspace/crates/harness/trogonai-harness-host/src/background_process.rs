//! Starting a process the runtime will not stay to watch.
//!
//! Every method here refuses by default. A host that cannot start a process it
//! will not stay to watch says nothing, and [`UnavailableProcesses`] is exactly
//! that: an implementation with no methods.

use std::path::Path;
use std::time::Duration;

use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

/// What a host could not do with a process it started and left running.
///
/// Only what a provider itself can raise is here; the rest belongs to the callers that raise
/// it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BackgroundProcessError {
    /// This host does not start processes it will not stay to watch.
    #[error("background processes are unsupported on this host")]
    Unsupported,
    /// The process did not start, or started without a process id.
    #[error("the background process could not be started")]
    SpawnFailed,
    /// The wrapper never said it was ready to be released.
    #[error("the background wrapper did not report itself ready")]
    WrapperNotReady,
    /// A prepared process could neither be reaped nor confirmed gone.
    #[error("what became of the background process cannot be established")]
    IdentityIndeterminate,
    /// The process id names a different run than the one being addressed.
    #[error("the process id no longer names the background process")]
    IdentityMismatch,
    /// The text handed over is not a process id.
    #[error("the process id is not a process id")]
    InvalidPid,
    /// Nothing is running under that process id.
    #[error("no process is running under that process id")]
    ProcessNotFound,
    /// This host cannot say which run a process id names.
    #[error("this host cannot identify the run behind a process id")]
    IdentityUnavailable,
    /// This host has no way at all to identify a run.
    #[error("this host has no way to identify the run behind a process id")]
    IdentityUnsupported,
    /// Something else went wrong, under the name the host gave it.
    #[error("{message}")]
    Failed {
        /// What went wrong.
        message: String,
    },
}

impl BackgroundProcessError {
    /// Records a host failure under the name the host gave it.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }
}

/// Whether a background process runs under an extra confinement.
#[derive(Clone, Copy, Debug, Default)]
pub enum Isolation<'profile> {
    /// Nothing beyond what the runtime process itself runs under.
    #[default]
    None,
    /// Under the macOS sandbox profile written at this path.
    MacosProfile(&'profile Path),
}

/// What to start, where, and where its output goes.
///
/// Here it is the path of the log itself: opening it is the one thing a host does with that
/// authority, and a host is the only thing that can hand a file to a child.
#[derive(Clone, Copy, Debug)]
pub struct SpawnRequest<'request> {
    /// The directory the command runs in.
    pub cwd: &'request Path,
    /// The file the command's output is appended to.
    pub log: &'request Path,
    /// What the command runs under.
    pub isolation: Isolation<'request>,
}

/// Whether letting go of a prepared process finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleanup {
    /// The process is gone and has been reaped.
    Confirmed,
    /// It is still there.
    TimedOut,
}

/// A background process that has been released and is running for real.
///
/// Both are consuming here too, and there is nothing to free alongside them: Rust drops what it
/// owns.
pub trait OwnedProcess: Send {
    /// Waits for the process to exit and reaps it.
    fn wait(self: Box<Self>);

    /// Lets go of the handle without touching the process.
    fn forget(self: Box<Self>);
}

/// A background process that has started and is waiting to be released.
pub trait PreparedProcess: Send {
    /// The process id of the wrapper, as the operating system reported it.
    fn pid(&self) -> &str;

    /// Closes the control pipes and waits for the wrapper to exit.
    fn close_and_wait(&mut self, token: Option<&ProcessInstanceToken>, timeout: Duration) -> Cleanup;

    /// Waits for the wrapper to exit without closing anything first.
    fn wait_for_exit(&mut self, token: Option<&ProcessInstanceToken>, timeout: Duration) -> bool;

    /// Hands the wrapper to something that will reap it later.
    fn detach_reaper(&mut self) -> bool;

    /// Sends the command through and lets the wrapper run it.
    ///
    /// # Errors
    ///
    /// Returns an error when the command could not be written through. The
    /// handle is still good afterwards, because the caller that could not
    /// release it still has to clean it up.
    fn release(&mut self, original_command: &str) -> Result<Box<dyn OwnedProcess>, BackgroundProcessError>;
}

/// What a host can do about processes it started and did not stay to watch.
///
/// Refusing is what an implementor that says nothing does here, so the second table is
/// [`UnavailableProcesses`] and has no methods.
pub trait BackgroundProcesses: Send + Sync {
    /// Starts a command blocked, before it has been told what to run.
    ///
    /// # Errors
    ///
    /// Returns an error when this host does not start background processes, or
    /// when the process did not start or never reported itself ready.
    fn spawn_prepared(&self, request: SpawnRequest<'_>) -> Result<Box<dyn PreparedProcess>, BackgroundProcessError> {
        let _ = request;
        Err(BackgroundProcessError::Unsupported)
    }

    /// Reads which run `pid` currently names.
    ///
    /// # Errors
    ///
    /// Returns an error when `pid` is not a process id, when nothing is running
    /// under it, or when this host cannot identify a run.
    fn capture_token(&self, pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        let _ = pid;
        Err(BackgroundProcessError::Unsupported)
    }

    /// Whether `pid` still names the run `expected` was captured from.
    ///
    /// A host that cannot capture a token answers that it cannot say, which is not the same as
    /// answering that the process is gone.
    fn match_token(&self, pid: &str, expected: &ProcessInstanceToken) -> TokenMatch {
        match self.capture_token(pid) {
            Ok(actual) if &actual == expected => TokenMatch::Matched,
            Ok(_) => TokenMatch::Mismatched,
            Err(BackgroundProcessError::ProcessNotFound) => TokenMatch::Missing,
            Err(_) => TokenMatch::Unavailable,
        }
    }

    /// Ends the process tree under `pid`, if it is still the run `expected` names.
    ///
    /// # Errors
    ///
    /// Returns [`BackgroundProcessError::IdentityMismatch`] when the process id
    /// names something else or nothing, [`BackgroundProcessError::IdentityIndeterminate`]
    /// when this host cannot say, and [`BackgroundProcessError::Unsupported`]
    /// when it does not signal processes at all.
    fn signal_process(&self, pid: &str, expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        let _ = (pid, expected);
        Err(BackgroundProcessError::Unsupported)
    }
}

/// A host that starts no background processes and identifies none.
///
/// Answering "cannot say" rather than "not running" is the point: a record checked against this
/// host keeps whatever it already said, rather than being declared dead by a host that would
/// say that about a process still serving requests.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableProcesses;

impl BackgroundProcesses for UnavailableProcesses {}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> ProcessInstanceToken {
        text.parse().expect("a well formed token")
    }

    struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

    impl BackgroundProcesses for Capturing {
        fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
            self.0.clone()
        }
    }

    #[test]
    fn a_host_that_says_nothing_refuses_everything_and_identifies_nothing() {
        let host = UnavailableProcesses;
        assert_eq!(host.capture_token("1"), Err(BackgroundProcessError::Unsupported));
        assert_eq!(
            host.signal_process("1", &token("linux:0123456789abcdef0123456789abcdef:7")),
            Err(BackgroundProcessError::Unsupported)
        );
        assert_eq!(
            host.match_token("1", &token("linux:0123456789abcdef0123456789abcdef:7")),
            TokenMatch::Unavailable
        );
    }

    #[test]
    fn a_captured_token_answers_whether_the_run_is_the_same_one() {
        let expected = token("linux:0123456789abcdef0123456789abcdef:7");
        let other = token("linux:0123456789abcdef0123456789abcdef:9");
        assert_eq!(
            Capturing(Ok(expected.clone())).match_token("1", &expected),
            TokenMatch::Matched
        );
        assert_eq!(Capturing(Ok(other)).match_token("1", &expected), TokenMatch::Mismatched);
    }

    #[test]
    fn a_process_that_is_gone_is_told_apart_from_a_host_that_cannot_say() {
        let expected = token("linux:0123456789abcdef0123456789abcdef:7");
        assert_eq!(
            Capturing(Err(BackgroundProcessError::ProcessNotFound)).match_token("1", &expected),
            TokenMatch::Missing
        );
        assert_eq!(
            Capturing(Err(BackgroundProcessError::IdentityUnavailable)).match_token("1", &expected),
            TokenMatch::Unavailable
        );
        assert_eq!(
            Capturing(Err(BackgroundProcessError::InvalidPid)).match_token("1", &expected),
            TokenMatch::Unavailable
        );
    }
}
