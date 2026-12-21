/// The on-disk format prefix.
pub const MAGIC: &str = "trogonai-file-index-v1\n";

/// The largest cache file the loader will read.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
