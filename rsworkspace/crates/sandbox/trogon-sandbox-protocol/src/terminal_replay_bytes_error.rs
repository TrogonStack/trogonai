use crate::constants::TERMINAL_REPLAY_BYTES_ENV;

/// The terminal replay size configuration is set but unusable.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum TerminalReplayBytesError {
    /// The value is not a non-negative integer number of bytes.
    #[error("{TERMINAL_REPLAY_BYTES_ENV} must be a non-negative integer number of bytes, got {found}")]
    NotANumber {
        /// The rejected value.
        found: String,
    },
    /// The variable is set to something that is not valid Unicode.
    #[error("{TERMINAL_REPLAY_BYTES_ENV} must be valid Unicode")]
    NotUnicode,
}
