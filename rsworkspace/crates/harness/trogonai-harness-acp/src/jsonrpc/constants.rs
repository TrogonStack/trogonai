/// How much is read from the source at a time.
pub(super) const BUFFER_BYTES: usize = 64 * 1024;

/// The largest frame that will be assembled rather than discarded.
///
/// A frame larger than this is drained to its newline and dropped, because the
/// alternative is letting whoever is on the other end of the pipe choose how
/// much memory this process holds.
pub const FRAME_RESOURCE_BYTE_LIMIT: usize = 8 * 1024 * 1024;

/// A frame arrived that was larger than the reader is willing to hold.
pub const REQUEST_FRAME_TOO_LARGE: i64 = -32000;
/// A frame arrived that was not JSON.
pub const PARSE_ERROR: i64 = -32700;
/// A frame arrived that was JSON but not a request.
pub const INVALID_REQUEST: i64 = -32600;
/// A request named a method this server does not have.
pub const METHOD_NOT_FOUND: i64 = -32601;
/// A request named a method but carried the wrong parameters for it.
pub const INVALID_PARAMS: i64 = -32602;
/// The agent has no resource with the requested identifier.
pub const RESOURCE_NOT_FOUND: i64 = -32002;
/// The server failed at something that was not the caller's doing.
pub const INTERNAL_ERROR: i64 = -32603;
/// `initialize` offered a protocol revision below every one the agent
/// can settle on.
pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
/// A request's durable write was refused, or the session's journal must be
/// reopened before it accepts more work.
pub const REOPEN_REQUIRED: i64 = -32021;
/// A request's durable write may have been stored, but the store could not
/// confirm it. Sending the request again may repeat it; reopen the session
/// to learn whether it was kept.
pub const OUTCOME_UNKNOWN: i64 = -32023;
/// A request was cancelled before it was carried out.
pub const REQUEST_CANCELLED: i64 = -32800;
