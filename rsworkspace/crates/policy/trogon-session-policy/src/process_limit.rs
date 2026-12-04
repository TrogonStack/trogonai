use crate::PolicyError;

/// The maximum number of guest processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessLimit(u32);

impl ProcessLimit {
    pub fn new(value: u32) -> Result<Self, PolicyError> {
        if !(1..=4096).contains(&value) {
            return Err(PolicyError::Limits);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}
