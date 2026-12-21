//! Spacing between requests to one configured provider.
//!
//! A free tier that allows a fixed number of requests a minute refuses the
//! one after that, and every refusal is a request spent. Waiting before
//! sending keeps a run under the limit rather than recovering after it.
//!
//! The spacing is the larger of two intervals: a floor the provider's
//! settings may declare, and one learned from the provider's own refusals. The
//! learned one starts at nothing, grows when the provider says a request came
//! too soon, and shrinks back to nothing as requests are accepted, so a
//! provider that never throttles is never paced.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

mod constants;
use constants::{LEARNED_FLOOR, LEARNED_MAX, LEARNED_START};

/// Where one provider's schedule stands.
#[derive(Clone, Copy)]
struct Schedule {
    /// When the latest reservation was taken. A reading earlier than this
    /// means the wall clock stepped backwards.
    reserved_at: SystemTime,
    /// The first moment the next request may be sent.
    next_slot: SystemTime,
    /// The spacing learned from the provider's refusals.
    learned: Duration,
}

/// The schedule of each paced provider, by binding identity.
///
/// Process-wide rather than per provider instance, because a process builds
/// several instances for one provider (the turn's route, the permission
/// reviewer, each subagent) and the provider counts their requests together.
/// The slot is a wall-clock reading because it is the one reading every
/// host clock shares: a monotonic reading is measured from whenever that
/// clock instance was made.
static SCHEDULES: OnceLock<Mutex<HashMap<[u8; 32], Schedule>>> = OnceLock::new();

fn with_schedules<T>(update: impl FnOnce(&mut HashMap<[u8; 32], Schedule>) -> T) -> T {
    let schedules = SCHEDULES.get_or_init(Mutex::default);
    let mut schedules = schedules.lock().unwrap_or_else(PoisonError::into_inner);
    update(&mut schedules)
}

/// Reserves the next send slot for `provider` and returns how long to wait
/// for it.
///
/// `floor` is the interval the provider's settings declare, if any. A
/// provider with no floor and nothing learned is not paced and leaves no
/// state behind.
///
/// The reservation is taken before the wait, so callers that arrive together
/// are spaced one interval apart from each other rather than all released at
/// once. A wall clock stepped backwards leaves a slot that seems far ahead;
/// that restarts the schedule at one interval from now instead of making
/// every caller wait out the step.
pub(crate) fn reserve(provider: [u8; 32], floor: Option<Duration>, now: SystemTime) -> Duration {
    with_schedules(|schedules| {
        let existing = schedules.get(&provider).copied();
        let learned = existing.map_or(Duration::ZERO, |schedule| schedule.learned);
        let interval = floor.unwrap_or_default().max(learned);
        if interval.is_zero() {
            return Duration::ZERO;
        }
        let wait = match existing {
            None => Duration::ZERO,
            Some(schedule) if now < schedule.reserved_at => interval,
            Some(schedule) => schedule.next_slot.duration_since(now).unwrap_or_default(),
        };
        let send_at = now + wait;
        schedules.insert(
            provider,
            Schedule {
                reserved_at: now,
                next_slot: send_at + interval,
                learned,
            },
        );
        wait
    })
}

/// Records that `provider` refused a request for coming too soon.
///
/// The learned interval doubles, from [`LEARNED_START`] up to
/// [`LEARNED_MAX`], and the next request waits at least that long from now.
///
/// When the refusal named its own wait (`retry_after`), the learned interval
/// never exceeds it and the next request is not sent before it. A provider
/// that says "one second" means one second: spacing wider than it asked
/// would only slow a run it has already said it will serve.
pub(crate) fn throttled(provider: [u8; 32], now: SystemTime, retry_after: Option<Duration>) {
    with_schedules(|schedules| {
        let schedule = schedules.entry(provider).or_insert(Schedule {
            reserved_at: now,
            next_slot: now,
            learned: Duration::ZERO,
        });
        let doubled = schedule.learned.saturating_mul(2).max(LEARNED_START).min(LEARNED_MAX);
        schedule.learned = retry_after.map_or(doubled, |asked| doubled.min(asked));
        schedule.reserved_at = schedule.reserved_at.max(now);
        let wait = retry_after.map_or(schedule.learned, |asked| asked.min(LEARNED_MAX).max(schedule.learned));
        schedule.next_slot = schedule.next_slot.max(now + wait);
    });
}

/// Records that `provider` accepted a request.
///
/// The learned interval relaxes by a tenth, and below [`LEARNED_FLOOR`] it is
/// dropped. Relaxing slowly and growing fast settles the spacing near the
/// provider's real limit, with an occasional refusal to find it.
pub(crate) fn accepted(provider: [u8; 32]) {
    with_schedules(|schedules| {
        if let Some(schedule) = schedules.get_mut(&provider) {
            let relaxed = schedule.learned.mul_f64(0.9);
            schedule.learned = if relaxed < LEARNED_FLOOR {
                Duration::ZERO
            } else {
                relaxed
            };
        }
    });
}

#[cfg(test)]
mod tests;
