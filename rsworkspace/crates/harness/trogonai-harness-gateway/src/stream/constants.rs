/// The largest single event line the decoder will assemble.
///
/// The cap exists because a line is buffered whole before it can be parsed, so without one a
/// provider that never sends a newline is an unbounded allocation.
pub const MAX_EVENT_LINE_BYTES: usize = 32 * 1024 * 1024;

/// Reads a `code: message` detail out of one error-shaped object.
/// The most bytes of a resolved model name a `response-metadata` event may name.
pub(super) const MAX_RESOLVED_MODEL_BYTES: usize = 128;

/// The most bytes of a canonical model slug a priced record may name.
pub(super) const MAX_CANONICAL_SLUG_BYTES: usize = 1024;

/// The most bytes of a provider's own words a failure detail keeps.
pub const MAX_PROVIDER_FAILURE_DETAIL_BYTES: usize = 600;
