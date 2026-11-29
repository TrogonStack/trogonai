//! Constants for this module.

/// The `wham/usage` request path: limit windows and credits.
pub const USAGE_PATH: &str = "/backend-api/wham/usage";
/// The `wham/profiles/me` request path: lifetime and daily token activity.
pub const PROFILE_PATH: &str = "/backend-api/wham/profiles/me";
/// The `wham/usage/daily-token-usage-breakdown` request path: usage by model
/// and surface.
pub const BREAKDOWN_PATH: &str = "/backend-api/wham/usage/daily-token-usage-breakdown";

/// Largest `wham/usage` response body accepted.
pub const USAGE_MAX_BODY_BYTES: usize = 256 * 1024;
/// Largest `wham/profiles/me` response body accepted. The profile grows with
/// daily buckets; a year is about 20 KB.
pub const PROFILE_MAX_BODY_BYTES: usize = 1024 * 1024;
/// Largest `daily-token-usage-breakdown` response body accepted.
pub const BREAKDOWN_MAX_BODY_BYTES: usize = 1024 * 1024;

pub(super) const MAX_LIMITS: usize = 16;
pub(super) const MAX_TEXT_BYTES: usize = 64;
/// Daily buckets kept: enough for a calendar month and a week.
pub(super) const MAX_DAYS: usize = 62;
/// Model and speed pairs, or surfaces, kept per day and tallied per period.
pub(super) const MAX_SHARES: usize = 32;
