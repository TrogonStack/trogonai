use trogonai_harness_types::Layout;

/// Rows published from a pending resume source in one frame.
pub const RESUME_PUBLICATION_ROWS_PER_FRAME: u32 = 64;

pub(super) const DEFAULT_SYSTEM_NOTICE_TEXT_STYLE: &str = "\x1b[38;5;250m";

pub(super) const DEFAULT_RED_STYLE: &str = "\x1b[38;5;252m";

pub(super) const DEFAULT_WARNING_STYLE: &str = "\x1b[38;5;252m";

pub(super) const DEFAULT_HINT_STYLE: &str = "\x1b[38;5;255m";

pub(super) const DEFAULT_DIM_STYLE: &str = "\x1b[38;5;245m";

pub(super) const DEFAULT_RESET_STYLE: &str = "\x1b[0m";

pub(super) const COMPLETED_GLYPH: &str = "\u{25cf}";

pub(super) const DENIED_GLYPH: &str = "\u{2298}";

pub(super) const CANCELLED_GLYPH: &str = "\u{25aa}";

pub(super) const DEFERRED_GLYPH: &str = "\u{21bb}";

pub(super) const UNKNOWN_GLYPH: &str = "\u{25cc}";

/// The terminal a transcript assumes until the first real size arrives.
pub(super) const DEFAULT_LAYOUT: Layout = match Layout::from_size(24, 80, 4) {
    Ok(layout) => layout,
    Err(_) => panic!("a 24-row terminal holds a 4-row footer"),
};
