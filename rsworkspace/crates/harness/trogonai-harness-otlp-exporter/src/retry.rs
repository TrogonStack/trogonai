//! When OTLP/HTTP says to try again, and how long to wait.
//!
//! The OTLP specification makes 429, 502, 503 and 504 retryable and every
//! other failure final; a server may say how long to wait with `Retry-After`,
//! and otherwise the client backs off exponentially with jitter. The whole
//! export, every retry included, stays inside the configured timeout.

use std::time::Duration;

use crate::constants::{BASE, CAP};

/// What an answer means for the request that got it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Accepted, perhaps with a partial rejection in the body.
    Accepted,
    /// Overloaded or briefly unavailable: send it again later.
    Retryable,
    /// Refused for good: sending it again would get the same answer.
    Final,
}

/// Classifies an HTTP status.
#[must_use]
pub const fn classify(status: u16) -> Answer {
    match status {
        200..=299 => Answer::Accepted,
        429 | 502 | 503 | 504 => Answer::Retryable,
        _ => Answer::Final,
    }
}

/// The wait a `Retry-After` value asks for, when it is a number of seconds.
///
/// The header may also be an HTTP date. A date needs a calendar to compare
/// against, and backing off instead is what the specification asks of a
/// client that has no usable value, so a date is treated as absent.
#[must_use]
pub fn retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<u64>().ok().map(Duration::from_secs)
}

/// How long to wait before retry `retry` (counting from zero), given
/// `random` bits for jitter.
///
/// Half the backoff is fixed and half is drawn, so retries from many
/// processes spread out without any of them retrying immediately.
#[must_use]
pub fn backoff(retry: u32, random: u64) -> Duration {
    let full = BASE.checked_mul(1 << retry.min(16)).map_or(CAP, |delay| delay.min(CAP));
    let half = full / 2;
    let span = u64::try_from(half.as_nanos()).unwrap_or(u64::MAX).max(1);
    half + Duration::from_nanos(random % span)
}

#[cfg(test)]
mod tests;
