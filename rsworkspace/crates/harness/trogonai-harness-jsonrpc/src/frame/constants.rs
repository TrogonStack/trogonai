/// The most header bytes one frame may carry before its blank line.
///
/// The base protocol defines two short header fields; a block longer than this
/// is not a header that anything conforming wrote.
pub const MAX_HEADER_BYTES: usize = 4 * 1024;
