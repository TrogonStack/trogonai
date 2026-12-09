use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::CallLimitError;
use crate::call_limit_wire::CallLimitWire;

/// How many requests a capped request rule lets through in each window: at most `maximum` in every fixed window of
/// `window_seconds`, the first window starting with the first matching request.
///
/// `maximum` is at least 1 and the window lasts from one second to one day; construction and deserialization both
/// refuse anything else. The contract carries the limit only; it does not count requests.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(try_from = "CallLimitWire", into = "CallLimitWire")]
pub struct CallLimit {
    maximum: u32,
    window_seconds: u32,
}

impl CallLimit {
    /// The longest window a limit may span.
    pub const MAX_WINDOW_SECONDS: u32 = 86_400;

    pub fn new(maximum: u32, window_seconds: u32) -> Result<Self, CallLimitError> {
        if maximum == 0 {
            return Err(CallLimitError::NoCalls);
        }
        if !(1..=Self::MAX_WINDOW_SECONDS).contains(&window_seconds) {
            return Err(CallLimitError::Window {
                max: Self::MAX_WINDOW_SECONDS,
            });
        }
        Ok(Self {
            maximum,
            window_seconds,
        })
    }

    pub fn maximum(&self) -> u32 {
        self.maximum
    }

    pub fn window_seconds(&self) -> u32 {
        self.window_seconds
    }

    pub fn window(&self) -> Duration {
        Duration::from_secs(u64::from(self.window_seconds))
    }
}

impl TryFrom<CallLimitWire> for CallLimit {
    type Error = CallLimitError;

    fn try_from(wire: CallLimitWire) -> Result<Self, Self::Error> {
        Self::new(wire.maximum, wire.window_seconds)
    }
}

impl From<CallLimit> for CallLimitWire {
    fn from(limit: CallLimit) -> Self {
        Self {
            maximum: limit.maximum,
            window_seconds: limit.window_seconds,
        }
    }
}
