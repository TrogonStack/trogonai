pub(super) const VERSION: u16 = 1;

pub(crate) const HEADER_BYTES: usize = 4 + 2 + 2 + 4 + 32;

/// Maximum encoded checkpoint size, header included.
pub const MAX_CHECKPOINT_BYTES: usize = 4 * 1024 * 1024;

pub(super) const MAX_HISTORY_TURNS: usize = 1024;
