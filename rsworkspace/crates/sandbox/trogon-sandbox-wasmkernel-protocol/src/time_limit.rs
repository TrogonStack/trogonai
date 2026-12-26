use std::num::NonZeroU64;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::TimeLimitError;

/// How long a command may run, in whole milliseconds and never zero.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TimeLimit(NonZeroU64);

impl TimeLimit {
    pub fn new(limit: Duration) -> Result<Self, TimeLimitError> {
        let millis = u64::try_from(limit.as_millis()).map_err(|_| TimeLimitError::TooLong)?;
        NonZeroU64::new(millis).map(Self).ok_or(TimeLimitError::Zero)
    }

    pub fn as_duration(self) -> Duration {
        Duration::from_millis(self.0.get())
    }
}
