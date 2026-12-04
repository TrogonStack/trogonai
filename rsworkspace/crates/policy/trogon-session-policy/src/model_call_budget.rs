use crate::PolicyError;

/// The maximum number of model calls in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCallBudget(u32);

impl ModelCallBudget {
    pub fn new(value: u32) -> Result<Self, PolicyError> {
        if !(1..=1024).contains(&value) {
            return Err(PolicyError::Limits);
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}
