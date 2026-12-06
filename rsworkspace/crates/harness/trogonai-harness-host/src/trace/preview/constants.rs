/// How much of the source [`terminal_preview`] reads before sanitizing it.
pub const TERMINAL_PREVIEW_SOURCE_BYTES: usize = 512;

pub(super) const ESCAPE: u8 = 0x1b;

/// The most fields a preview names before it says `...` instead.
pub(super) const MAX_LISTED_FIELDS: usize = 6;

/// How deep a preview descends before reporting a field count instead.
pub(super) const MAX_DEPTH: usize = 2;
