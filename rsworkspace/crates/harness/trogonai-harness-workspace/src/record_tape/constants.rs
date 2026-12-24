/// The five bytes every tape starts with, version byte included.
pub const MAGIC: [u8; 5] = *b"TGTP\x01";

/// Bytes of header that are always present, before the version tail.
pub(super) const FIXED_HEADER_BYTES: usize = MAGIC.len() + 2 + 2 + 8 + 1;

/// Bytes of frame header that precede every payload.
pub(super) const FRAME_HEADER_BYTES: usize = 9;

/// The extension every tape carries.
pub const TAPE_EXTENSION: &str = "trogonaitape";

/// Where tapes go when there is no home directory to keep them under.
pub(super) const AUTOMATIC_TAPE_DIR: &str = "trogonai-recordings";

/// The temporary directory used when the environment names none.
pub(super) const DEFAULT_TMPDIR: &str = "/tmp";

/// The longest version string a header can declare, in bytes.
pub(super) const MAX_VERSION_BYTES: usize = 255;
