//! How an elapsed time is written for a reader.

use std::time::Duration;

/// `duration` in seconds with two decimals, rounded to the nearest hundredth.
pub(crate) fn seconds(duration: Duration) -> String {
    let hundredths = duration.as_millis().saturating_add(5) / 10;
    format!("{}.{:02}s", hundredths / 100, hundredths % 100)
}

/// `duration` in seconds with one decimal, matching a `{:.1}` footer.
pub(crate) fn tenths(duration: Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

#[cfg(test)]
#[path = "duration_text_tests.rs"]
mod tests;
