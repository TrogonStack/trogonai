/// Wire contract version, echoed in the opt-in response and every event.
pub const VERSION: u32 = 1;

/// Longest content, in bytes, a single event may carry.
pub const MAX_CONTENT_BYTES: usize = 64 * 1024;
