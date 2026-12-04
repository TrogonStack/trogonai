//! `Clock` and `Timer` over the WASI clocks, shared by every guest that
//! imports them. Each guest includes this file with `#[path]` so that it
//! runs against that guest's own `wit-bindgen` bindings.

use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use trogonai_harness_host::{Clock, Timer};

use crate::bindings::wasi::clocks::{monotonic_clock, system_clock};

/// Wall time from the system clock; elapsed time from the monotonic clock,
/// counted from when this was made.
#[derive(Debug)]
pub(crate) struct WasiClock {
    start: u64,
}

impl WasiClock {
    pub(crate) fn new() -> Self {
        Self {
            start: monotonic_clock::now(),
        }
    }
}

impl Clock for WasiClock {
    fn now(&self) -> SystemTime {
        let instant = system_clock::now();
        let nanos = Duration::from_nanos(u64::from(instant.nanoseconds));
        if instant.seconds >= 0 {
            SystemTime::UNIX_EPOCH + Duration::from_secs(instant.seconds.unsigned_abs()) + nanos
        } else {
            SystemTime::UNIX_EPOCH - Duration::from_secs(instant.seconds.unsigned_abs()) + nanos
        }
    }

    fn elapsed(&self) -> Duration {
        Duration::from_nanos(monotonic_clock::now().saturating_sub(self.start))
    }
}

/// Sleeps on the WASI monotonic clock.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WasiTimer;

/// Nanoseconds to pass to `wasi:clocks/monotonic-clock.wait-for`.
///
/// A duration longer than `u64` nanoseconds saturates instead of wrapping, so
/// a long wait cannot turn into an instant wake.
fn wait_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[async_trait]
impl Timer for WasiTimer {
    async fn sleep(&self, duration: Duration) {
        monotonic_clock::wait_for(wait_nanos(duration)).await;
    }
}

#[cfg(test)]
#[path = "wasi_clock_tests.rs"]
mod tests;
