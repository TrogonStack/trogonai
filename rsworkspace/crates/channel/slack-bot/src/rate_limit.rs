use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Token-bucket rate limiter. Enforces a minimum interval between calls.
/// Thread-safe; cheap to clone (Arc-wrapped internally by callers).
pub struct RateLimiter {
    min_interval: Duration,
    last: Mutex<Option<Instant>>,
}

impl RateLimiter {
    /// Create a limiter that allows `rps` requests per second (must be > 0).
    pub fn new(rps: f32) -> Self {
        let secs = 1.0 / rps;
        let min_interval = Duration::from_secs_f32(secs);
        Self {
            min_interval,
            last: Mutex::new(None),
        }
    }

    /// Wait until the next slot is available, then claim it.
    pub async fn acquire(&self) {
        let sleep_for = {
            let mut guard = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match *guard {
                None => {
                    *guard = Some(Instant::now());
                    None
                }
                Some(last_instant) => {
                    let elapsed = last_instant.elapsed();
                    if elapsed >= self.min_interval {
                        *guard = Some(Instant::now());
                        None
                    } else {
                        let sleep_for = self.min_interval - elapsed;
                        Some(sleep_for)
                    }
                }
            }
        };

        if let Some(duration) = sleep_for {
            tokio::time::sleep(duration).await;
            let mut guard = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests;
