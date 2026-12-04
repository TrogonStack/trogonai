/// A machine id was empty, too long, or held a character InstaBox cannot use.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("a machine id is 1 to 64 letters, digits, or - _ .")]
pub struct MachineIdError;
