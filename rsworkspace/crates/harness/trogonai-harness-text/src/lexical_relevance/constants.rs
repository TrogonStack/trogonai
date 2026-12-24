/// The longest query the preparer accepts.
pub const MAX_QUERY_BYTES: usize = 4 * 1024;

/// The most distinct tokens one query may carry.
///
/// Distinct tokens require at least one byte each and a separator between them.
pub const MAX_QUERY_TOKENS: usize = MAX_QUERY_BYTES.div_ceil(2);
