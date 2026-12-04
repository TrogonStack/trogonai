use super::parser::{ByteDisplayUnit, DecodedRune};

/// Which revision of the checkpoint payload this build writes.
pub const CHECKPOINT_SCHEMA_REVISION: u16 = 3;

/// The revision whose links carried no OSC 8 parameters, still read.
pub(crate) const CHECKPOINT_LEGACY_REVISION: u16 = 1;

/// The first revision that saves the cells a last-column character replaced.
pub(crate) const CHECKPOINT_LAST_COLUMN_REVISION: u16 = 3;

/// The four bytes every checkpoint payload starts with.
pub(crate) const CHECKPOINT_MAGIC: &[u8; 4] = b"TGTE";

/// The most replies one feed may produce.
pub const MAX_REPLY_EFFECTS: usize = 16;

/// The most bytes one reply may carry.
pub const MAX_REPLY_EFFECT_BYTES: usize = 256;

/// The most bytes every reply of one feed may carry together.
pub const MAX_REPLY_EFFECT_TOTAL_BYTES: usize = 4096;

pub(crate) const MAX_CSI_PARAMS: usize = 16;

pub(crate) const MAX_CSI_INTERMEDIATES: usize = 2;

pub(crate) const MAX_STRING_BYTES: usize = 4096;

pub(crate) const MAX_SYNC_BYTES: usize = 1024 * 1024;

pub(crate) const MAX_POOL_ENTRIES: usize = 65_535;

pub(crate) const MAX_HYPERLINK_POOL_BYTES: usize = 4 * 1024 * 1024;

pub(crate) const MAX_COMBINING_POOL_BYTES: usize = 4 * 1024 * 1024;

/// The two bits of the style byte the wire form does not use.
pub(crate) const STYLE_FLAG_PADDING: u8 = 0xc0;

/// The mode bits a checkpoint may claim are on.
pub(crate) const MOUSE_MODE_BITS: u16 = 0x3f;

/// The parameter array is indexed by a `u8` count, so the count must fit it.
const _: () = assert!(MAX_CSI_PARAMS <= u8::MAX as usize);

/// How many new links a grid takes before it looks for ones no cell uses.
pub(crate) const HYPERLINK_COMPACT_INTERVAL: usize = 256;

/// What one byte that starts no character draws: one replacement character,
/// one cell wide.
pub(crate) const REPLACEMENT_UNIT: ByteDisplayUnit = ByteDisplayUnit {
    byte_len: 1,
    cell_width: 1,
};

/// What a byte that is not a character decodes to.
pub(crate) const REPLACEMENT_RUNE: DecodedRune = DecodedRune {
    codepoint: char::REPLACEMENT_CHARACTER,
    len: 1,
};

/// How far past a character the bytes of a later read are looked at to see
/// whether they continue it.
pub(crate) const JOIN_LOOKAHEAD_BYTES: usize = 16;
