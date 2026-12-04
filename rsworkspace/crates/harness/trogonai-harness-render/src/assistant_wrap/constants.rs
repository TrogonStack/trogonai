/// Maximum source bytes retained in one zero-width literal-output row.
pub const LITERAL_COMMAND_ZERO_WIDTH_ROW_BYTE_LIMIT: usize = 256;

/// How many bytes a cursor first validates. The wrapper makes a cursor for each
/// wrap decision and usually asks about a few units near its start, so
/// validating the whole rest of the text each time made wrapping quadratic in
/// its length. Each further validation doubles the window, so a cursor that
/// does walk far still validates in time linear in the distance.
pub(super) const UNIT_WINDOW_BYTES: usize = 256;

/// How far past a unit's start `width::display_unit_at` can look: an emoji
/// sequence is at most ten code points of four bytes. A unit that starts this
/// far before the end of a validated window reads the same as it would with
/// the whole text validated.
pub(super) const UNIT_LOOKAHEAD_BYTES: usize = 64;
