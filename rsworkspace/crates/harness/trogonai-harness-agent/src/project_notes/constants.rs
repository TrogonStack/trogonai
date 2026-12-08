/// Where the notes live, relative to the workspace root.
pub const NOTES_PATH: &str = ".memory/NOTES.md";

/// How much of the notes a turn is shown.
pub(crate) const NOTES_LIMIT_BYTES: usize = 16 * 1024;

/// What the notes are for, as the agent is told.
pub(super) const WHAT_TO_KEEP: &str = "anything from this conversation a later session would need and could not get \
from the code: the user's rules and preferences, decisions, people, and plans";

/// The largest notes file read at all; anything bigger is not notes.
pub(super) const NOTES_CEILING_BYTES: u64 = 1024 * 1024;

/// How much of a change to the notes the model is shown when its answer goes
/// back for it.
pub(super) const CHANGE_LIMIT_BYTES: usize = 4 * 1024;

/// How often one turn's answer goes back for notes changed elsewhere. Notes
/// that keep changing would otherwise hold the turn open; the benchmark behind
/// ADR#0101 saw three changes settle in three notes.
pub(super) const CHANGE_NOTES_PER_TURN: usize = 3;
