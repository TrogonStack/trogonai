/// How many changes the tracker keeps before it forgets the oldest.
pub const MAX_TRACKED_CHANGES: usize = 100;

/// The largest file whose contents are held for an undo.
///
/// A preimage lives in memory for as long as the change is on the stack, and a
/// hundred of them at once is the bound that matters. Past this the change is
/// still recorded, and recorded as not undoable.
pub const MAX_CAPTURED_BYTES: u64 = 10 * 1024 * 1024;
