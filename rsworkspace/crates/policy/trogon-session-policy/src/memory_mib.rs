use crate::PolicyError;

/// A memory ceiling in mebibytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryMib(u32);

impl MemoryMib {
    pub fn new(value: u32) -> Result<Self, PolicyError> {
        if !(1..=131072).contains(&value) {
            return Err(PolicyError::Limits);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}
