use serde::{Deserialize, Serialize};

use crate::{CommandTimeoutStatus, OutputTruncation};

/// What a command left behind when it ended.
///
/// An omitted `timed_out` or `truncated` reads as the cleared state, and the cleared state is left off the wire.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The command exceeded its deadline and was killed; `exit_code` is [`CommandOutput::TIMED_OUT_EXIT_CODE`].
    #[serde(default, skip_serializing_if = "CommandTimeoutStatus::is_within_deadline")]
    pub timed_out: CommandTimeoutStatus,
    /// Stdout or stderr exceeded the retention cap and its middle was dropped.
    #[serde(default, skip_serializing_if = "OutputTruncation::is_complete")]
    pub truncated: OutputTruncation,
}

impl CommandOutput {
    /// A provider that reports the terminating signal separately uses the shell's 128 + signal convention.
    pub fn from_exit(code: Option<i32>, signal: Option<i32>) -> Option<i32> {
        match signal {
            Some(signal @ 1..=127) => Some(128 + signal),
            _ => code,
        }
    }

    pub fn process_exit_code(status: std::process::ExitStatus) -> Option<i32> {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            Self::from_exit(status.code(), status.signal())
        }
        #[cfg(not(unix))]
        status.code()
    }

    /// The `exit_code` every worker reports alongside a timeout, so a caller can tell a deadline kill from a command
    /// that exited on its own without knowing which provider ran it.
    pub const TIMED_OUT_EXIT_CODE: i32 = -1;
}

#[cfg(test)]
mod exit_tests {
    use super::CommandOutput;

    #[test]
    fn preserves_native_status_and_reports_known_signals() {
        assert_eq!(CommandOutput::from_exit(Some(125), None), Some(125));
        assert_eq!(CommandOutput::from_exit(None, Some(9)), Some(137));
        assert_eq!(CommandOutput::from_exit(Some(0), Some(9)), Some(137));
        assert_eq!(CommandOutput::from_exit(Some(7), Some(0)), Some(7));
        assert_eq!(CommandOutput::from_exit(None, None), None);
    }
}
