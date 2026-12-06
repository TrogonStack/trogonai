use crate::PolicyError;

/// A command deadline in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandSeconds(u32);

impl CommandSeconds {
    pub fn new(value: u32) -> Result<Self, PolicyError> {
        if !(1..=3600).contains(&value) {
            return Err(PolicyError::Limits);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}
