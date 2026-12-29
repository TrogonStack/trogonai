pub(crate) const MISSING_MODEL: &str = "model_not_found";
pub(crate) const REQUEST_TOO_LARGE: &str = "request_too_large";

pub(crate) const MAX_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum accumulated UTF-8 text the managed primary stream may emit.
pub const PRIMARY_MAX_TEXT_BYTES: usize = 64 * 1024;
/// Maximum output tokens allowed for a managed primary response.
pub const PRIMARY_MAX_OUTPUT_TOKENS: u64 = 4096;
