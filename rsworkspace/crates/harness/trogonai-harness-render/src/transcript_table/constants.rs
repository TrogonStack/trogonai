/// A wrapped column keeps at least this many cells, or its natural width when
/// narrower, so its text stays legible and every two-cell rune still fits.
pub(super) const MIN_COLUMN_WIDTH: usize = 3;

/// Fractional bits of the shared scale applied to natural widths.
pub(super) const SCALE_BITS: u32 = 16;

pub(super) const SGR_RESET: &str = "\x1b[0m";

pub(super) const OSC8_CLOSE: &str = "\x1b]8;;\x1b\\";
