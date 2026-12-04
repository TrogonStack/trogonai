//! Constants for this module.

/// The path for a plan's credits and allowance.
pub const BILLING_PATH: &str = "/billing?format=credits";
/// The path for the plan's name and pay-as-you-go setting.
pub const SETTINGS_PATH: &str = "/settings";
/// Largest response body accepted from either endpoint.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

pub(super) const MAX_PRODUCTS: usize = 16;
pub(super) const MAX_TEXT_BYTES: usize = 64;
pub(super) const MAX_URL_BYTES: usize = 512;
// A period can run over its allowance; anything past this is not a usage
// figure.
pub(super) const MAX_PERCENT: f64 = 10_000.0;
// A billion dollars.
pub(super) const MAX_CENTS: i64 = 100_000_000_000;
