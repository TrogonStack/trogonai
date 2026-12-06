//! A clock that only moves when told to.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::Clock;

/// A clock that starts at the Unix epoch and only moves when told to.
#[derive(Debug, Clone, Default)]
pub struct FixedClock {
    offset: Arc<Mutex<Duration>>,
}

impl FixedClock {
    /// A clock sitting at the epoch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves time forward.
    pub fn advance(&self, by: Duration) {
        let mut offset = self.offset.lock().expect("clock poisoned");
        *offset += by;
    }
}

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + *self.offset.lock().expect("clock poisoned")
    }

    fn elapsed(&self) -> Duration {
        *self.offset.lock().expect("clock poisoned")
    }
}
