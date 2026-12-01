use crate::constants::MAX_COMMAND_BYTES;

/// A command that cannot be handed to the Agent37 exec endpoint.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum GuestCommandError {
    #[error("the command is larger than the {MAX_COMMAND_BYTES} bytes the exec endpoint is trusted to carry")]
    TooLarge,
    #[error("a command word contains NUL")]
    Nul,
}
