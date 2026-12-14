//! How an elapsed time is written for a reader.

use std::time::Duration;

/// `duration` in seconds with two decimals, rounded to the nearest hundredth.
pub(crate) fn seconds(duration: Duration) -> String {
    let hundredths = duration.as_millis().saturating_add(5) / 10;
    format!("{}.{:02}s", hundredths / 100, hundredths % 100)
}

#[cfg(test)]
#[path = "duration_text_tests.rs"]
mod tests;
