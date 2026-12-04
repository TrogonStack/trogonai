use crate::PolicyError;

/// The maximum request payload size in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadBytes(u32);

impl PayloadBytes {
    pub fn new(value: u32) -> Result<Self, PolicyError> {
        if !(1..=33554432).contains(&value) {
            return Err(PolicyError::Limits);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}
