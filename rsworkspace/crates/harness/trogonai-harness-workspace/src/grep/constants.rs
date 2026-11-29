/// How many matches are rendered to a model.
pub const OUTPUT_CAP: usize = 200;

/// How many matches a search collects before it stops.
pub const COLLECTION_CAP: usize = 2000;

/// How much of a file a search reads at a time, and how much of a matching
/// line it keeps.
///
/// A line no longer than this is matched whole. A longer one is matched a piece
/// at a time, carrying enough of each piece into the next that a needle split
/// across the edge is still found.
pub const SCAN_WINDOW_BYTES: usize = 64 * 1024;

/// The largest compiled program a regular expression may build.
pub const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;
