use std::fmt;
use std::num::NonZeroU32;

/// One attempt of an import. Attempts are numbered from 1; `FileImportRequested`
/// opens attempt 1 and each `FileImportRetried` opens the next (ADR#0108,
/// section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttemptNumber(NonZeroU32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AttemptNumberError {
    #[error("attempt numbers start at 1")]
    Zero,
    #[error("attempt number cannot advance past {max}", max = u32::MAX)]
    Exhausted,
}

impl AttemptNumber {
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    pub fn new(value: u32) -> Result<Self, AttemptNumberError> {
        NonZeroU32::new(value).map(Self).ok_or(AttemptNumberError::Zero)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }

    pub fn next(self) -> Result<Self, AttemptNumberError> {
        self.0.checked_add(1).map(Self).ok_or(AttemptNumberError::Exhausted)
    }
}

impl fmt::Display for AttemptNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests;
