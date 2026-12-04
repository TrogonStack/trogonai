pub(super) const ESC: u8 = 0x1b;

pub(super) const BEL: u8 = 0x07;

/// The longest control sequence (CSI or two-byte escape) recognized as one.
///
/// Real sequences are a handful of bytes. A longer run is not a sequence a
/// terminal would act on, and is shown rather than silently dropped.
pub(super) const MAX_SEQUENCE_BYTES: usize = 64;

/// The longest control string (OSC, DCS, APC, PM, SOS) recognized as one.
///
/// A hyperlink's URL rides in an OSC string, so this is larger than
/// [`MAX_SEQUENCE_BYTES`]. Past it, a string introducer that never ended does
/// not get to swallow the rest of the output.
pub(super) const MAX_CONTROL_STRING_BYTES: usize = 4096;

/// How much of an unfinished line is held back in case a carriage return
/// redraws it.
///
/// A redrawn progress line is cleared on every return and stays short. A line
/// longer than this is released so a reader is not kept waiting for its end.
pub(super) const MAX_HELD_LINE_BYTES: usize = 4096;
