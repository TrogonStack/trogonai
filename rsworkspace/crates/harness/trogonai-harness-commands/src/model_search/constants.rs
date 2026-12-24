/// The characters a query is broken apart at.
pub(super) const SPLITTERS: [char; 4] = [' ', '-', '/', '_'];

/// How many pieces of a query are looked at.
///
/// A query longer than this is somebody leaning on the keyboard, and the tokens
/// past the limit would not change the ordering.
pub(super) const MAX_QUERY_TOKENS: usize = 16;
