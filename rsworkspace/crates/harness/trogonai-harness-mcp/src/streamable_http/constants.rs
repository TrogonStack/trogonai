use super::MODERN_PROTOCOL_VERSION;

/// The protocol version this transport speaks.
pub const PROTOCOL_VERSION: &str = MODERN_PROTOCOL_VERSION;

/// How many events one response may be cut into before it is refused.
pub const MAX_SSE_EVENTS: usize = 1024;

/// How deep a tool's input schema may nest before it is refused.
///
/// A schema is walked recursively looking for header annotations, and a schema
/// that nests without end would otherwise walk without end.
pub const MAX_TOOL_SCHEMA_DEPTH: usize = 64;

/// The largest integer that survives a round trip through a JSON number.
///
/// An integer beyond this cannot be sent as a header and read back as itself,
/// so it is refused rather than quietly rounded.
pub const MAX_JSON_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// The prefix an escaped header value carries.
pub(super) const ENCODED_HEADER_PREFIX: &str = "=?base64?";

/// The suffix an escaped header value carries.
pub(super) const ENCODED_HEADER_SUFFIX: &str = "?=";

pub(super) const LEGACY_SESSIONLESS_INVALID_REQUEST_CODE: i64 = -32_004;

pub(super) const LEGACY_SESSION_REQUIRED_CODE: i64 = -32_000;

pub(super) const LEGACY_MISSING_SESSION_HEADER_CODE: i64 = -32_600;

/// The protocol-defined errors a modern server refuses a request with at `400`:
/// header mismatch, missing required client capability and unsupported
/// protocol version.
pub(super) const MODERN_REFUSAL_CODES: [i64; 3] = [-32_020, -32_021, -32_022];
