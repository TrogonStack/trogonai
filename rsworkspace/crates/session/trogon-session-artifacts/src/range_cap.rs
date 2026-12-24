use std::num::NonZeroU64;

/// The most bytes a single range response may carry. It is deployment-specific, so it is
/// configuration rather than a schema constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeCap(NonZeroU64);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("range cap must be greater than zero")]
pub struct RangeCapError;

impl RangeCap {
    pub fn new(bytes: u64) -> Result<Self, RangeCapError> {
        NonZeroU64::new(bytes).map(Self).ok_or(RangeCapError)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}
