use std::env::VarError;

use trogon_std::env::ReadEnv;

pub use crate::constants::{MAX_TERMINAL_OUTPUT_CHUNK_BYTES, MAX_TERMINALS_PER_LEASE, TERMINAL_REPLAY_BYTES_ENV};
use crate::{TerminalReplayBytesError, TerminalReplayRing};

/// The replay ring size a configuration value asks for. An absent value means the default; a value that is not a
/// non-negative integer is an error, and one above the ring maximum is clamped to it.
pub fn terminal_replay_bytes_from_value(value: Option<&str>) -> Result<usize, TerminalReplayBytesError> {
    let Some(text) = value else {
        return Ok(TerminalReplayRing::DEFAULT_CAPACITY);
    };
    text.trim()
        .parse::<usize>()
        .map(|bytes| bytes.min(TerminalReplayRing::MAX_CAPACITY))
        .map_err(|_| TerminalReplayBytesError::NotANumber {
            found: text.to_string(),
        })
}

/// The replay ring size configured in [`TERMINAL_REPLAY_BYTES_ENV`]. Unset means the default; an unusable value is
/// an error so a worker refuses to start instead of running with a size nobody asked for.
pub fn terminal_replay_bytes_from_env(env: &impl ReadEnv) -> Result<usize, TerminalReplayBytesError> {
    match env.var(TERMINAL_REPLAY_BYTES_ENV) {
        Ok(value) => terminal_replay_bytes_from_value(Some(&value)),
        Err(VarError::NotPresent) => terminal_replay_bytes_from_value(None),
        Err(VarError::NotUnicode(_)) => Err(TerminalReplayBytesError::NotUnicode),
    }
}
