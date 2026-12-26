/// The arguments do not form a [`Command`](crate::Command).
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
pub enum CommandError {
    #[error("the command names no program")]
    NoProgram,
    #[error("a command argument holds a NUL byte")]
    Nul,
}
