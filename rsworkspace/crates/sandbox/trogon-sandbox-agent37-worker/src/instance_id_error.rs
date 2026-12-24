/// An instance id was empty, longer than 64 bytes, or held a character other than a letter or digit.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("an instance id is 1 to 64 letters or digits")]
pub struct InstanceIdError;
