//! Constants for this module.

/// Largest response body accepted from either AI Gateway endpoint.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Most model rows kept from one response.
pub const MAX_MODELS: usize = 256;
pub(crate) const MAX_MODEL_NAME_BYTES: usize = 256;
