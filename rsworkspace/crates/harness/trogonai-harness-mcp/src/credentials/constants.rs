/// How long before its stated expiry a token is treated as already gone.
///
/// A token that expires while a request is in flight is a request that fails
/// for a reason nobody can act on, so it is refreshed a minute early instead.
pub const EXPIRY_SKEW_MS: i64 = 60 * 1000;

/// The longest OAuth metadata document that is read.
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

/// How many times one call may re-authorize for a wider scope before it stops.
pub const MAX_SCOPE_REAUTHORIZATIONS: u8 = 2;
