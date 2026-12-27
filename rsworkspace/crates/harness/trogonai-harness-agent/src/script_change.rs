//! What a code-mode program did that somebody has to be told about.
//!
//! A file it changed or a command it ran: both are approved one at a time,
//! written down before they start, never made twice by a rerun, and named under
//! the program's result.

use std::fmt;

use serde::{Deserialize, Serialize};
use trogonai_harness_text::{TerminalSafe, clip_head_tail, mask_secrets};

use crate::constants::MAX_REPORTED_COMMAND_BYTES;
use crate::file_change::FileChange;

/// A command as reports and records name it: without its secrets, and cut in
/// the middle when it is too long to list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CommandLine(String);

impl CommandLine {
    /// The command line as it may be shown and stored.
    #[must_use]
    pub fn of(command: &str) -> Self {
        // Masked first: a cut could leave part of a secret that no longer
        // reads as one.
        let masked = mask_secrets(command).into_string();
        Self(
            clip_head_tail(&masked, MAX_REPORTED_COMMAND_BYTES, |_| " ... ".to_owned())
                .text
                .into_owned(),
        )
    }

    /// The text itself.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommandLine {
    /// What could end a line or steer a terminal is encoded, so a command of
    /// several lines is still one line of a list.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "`{}`",
            TerminalSafe::encode(self.0.as_bytes(), 4 * MAX_REPORTED_COMMAND_BYTES).as_str()
        )
    }
}

/// A command as a record of changes holds it, told apart from a file change by
/// its `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommandChange {
    /// A command that was run.
    Command {
        /// The command.
        command: CommandLine,
    },
}

/// One thing a program did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScriptChange {
    /// It changed a file.
    File(FileChange),
    /// It ran a command, which counts as a change whatever the command does:
    /// nobody but the command knows what that was.
    Command(CommandChange),
}

impl ScriptChange {
    /// The change of running `command`.
    #[must_use]
    pub const fn ran(command: CommandLine) -> Self {
        Self::Command(CommandChange::Command { command })
    }

    /// Whether it is a command.
    #[must_use]
    pub const fn is_command(&self) -> bool {
        matches!(self, Self::Command(_))
    }

    /// What it is about, for a line that cannot say it happened.
    #[must_use]
    pub fn subject(&self) -> String {
        match self {
            Self::File(change) => change.subject(),
            Self::Command(CommandChange::Command { command }) => command.to_string(),
        }
    }
}

impl From<FileChange> for ScriptChange {
    fn from(change: FileChange) -> Self {
        Self::File(change)
    }
}

#[cfg(test)]
mod tests;
