use std::num::NonZeroU64;

/// How many leading journal messages may be inspected before the scan fails closed.
///
/// Shared with the Session retained scanner in `trogon-session-store`.
pub const DEFAULT_MAX_PREFIX_SCAN: NonZeroU64 = trogon_session_store::DEFAULT_MAX_PREFIX_SCAN;
