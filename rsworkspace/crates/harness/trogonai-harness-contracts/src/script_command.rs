//! Commands a code-mode program runs, and what it is told of them.
//!
//! A program cannot come back to a command later: it has no session to watch
//! and nobody is told what it left behind. So a tool that lets programs run
//! commands runs each one to its end, and answers with how it ended rather than
//! with the text a model would read.

use std::time::Duration;

use serde::{Deserialize, Serialize};

mod constants;
pub use constants::{DEFAULT_SCRIPT_COMMAND_TIMEOUT, MAX_SCRIPT_COMMAND_TIMEOUT};

/// A command a program asked for, as the tool will run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptCommand {
    command: String,
    timeout: Duration,
}

impl ScriptCommand {
    /// `command`, held to the `timeout` its call or its tool gives it, or to
    /// [`DEFAULT_SCRIPT_COMMAND_TIMEOUT`] where neither does: a program waits for
    /// a command to end, so one that never does must be ended.
    ///
    /// # Errors
    ///
    /// Says so when the timeout is longer than [`MAX_SCRIPT_COMMAND_TIMEOUT`].
    pub fn new(command: impl Into<String>, timeout: Option<Duration>) -> Result<Self, String> {
        let timeout = timeout.unwrap_or(DEFAULT_SCRIPT_COMMAND_TIMEOUT);
        if timeout > MAX_SCRIPT_COMMAND_TIMEOUT {
            return Err(format!(
                "a script can give a command at most {} seconds.",
                MAX_SCRIPT_COMMAND_TIMEOUT.as_secs()
            ));
        }
        Ok(Self {
            command: command.into(),
            timeout,
        })
    }

    /// The command line, as the person approving it reads it.
    #[must_use]
    pub fn command(&self) -> &str {
        &self.command
    }

    /// How long it may run before it and everything it started are ended.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// How a command a program ran ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandEnding {
    /// It ended with this status. One a signal ended has 128 more than the
    /// signal's number, as a shell reports it.
    Exited(i64),
    /// It outlasted its time, and was ended with everything it had started.
    TimedOut,
    /// It never started, so it did nothing.
    NotStarted,
    /// It started, and nobody can say how it ended.
    Unknown,
}

/// What became of one command a program ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    /// How it ended.
    pub ending: CommandEnding,
    /// What it printed, cleared of secrets and of terminal controls, and cut
    /// to what a program may hold.
    pub output: String,
    /// Whether any of what it printed is missing from `output`.
    pub truncated: bool,
    /// Why there is no status, when there is none.
    pub problem: Option<String>,
}

#[cfg(test)]
mod tests;
