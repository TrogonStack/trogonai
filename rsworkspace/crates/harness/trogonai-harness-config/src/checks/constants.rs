/// The settings key for declared checks.
pub const CHECKS_KEY: &str = "checks";

/// The most checks one file may declare.
pub(super) const MAX_CHECKS: usize = 32;
/// The most inputs one check may declare.
pub(super) const MAX_INPUTS: usize = 256;
/// How long a check runs when it does not say.
pub(super) const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// The longest a check may say it runs.
pub(super) const MAX_TIMEOUT_SECS: u64 = 600;
