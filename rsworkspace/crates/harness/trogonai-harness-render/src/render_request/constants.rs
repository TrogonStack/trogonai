/// Number of negative phases before the visible animation cycle.
pub const ANIMATION_PADDING: i16 = 8;

pub(super) const ANIMATION_MAX_PHASE: i16 = 31;

/// Delay between animation frames.
pub const ANIMATION_INTERVAL_MS: i64 = 50;

/// Maximum input-pending cancellations before a frame must proceed.
pub const MAX_CONSECUTIVE_INPUT_PENDING_ABORTS: u8 = 4;

/// Marker blink half-period, measured in animation frames.
pub const BLINK_HALF_PERIOD_FRAMES: i16 = 10;

const _: () = assert!((ANIMATION_MAX_PHASE + ANIMATION_PADDING + 1) % (2 * BLINK_HALF_PERIOD_FRAMES) == 0);
const _: () = assert!(BLINK_HALF_PERIOD_FRAMES as i64 * ANIMATION_INTERVAL_MS == 500);
