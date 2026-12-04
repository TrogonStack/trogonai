/// Where the notes live, relative to the workspace root.
pub const NOTES_PATH: &str = ".memory/NOTES.md";

/// How much of the notes a turn is shown.
pub(super) const NOTES_LIMIT_BYTES: usize = 16 * 1024;

/// What the notes are for, as the agent is told.
pub(super) const WHAT_TO_KEEP: &str = "anything from this conversation a later session would need and could not get \
from the code: the user's rules and preferences, decisions, people, and plans";

/// The largest notes file read at all; anything bigger is not notes.
pub(super) const NOTES_CEILING_BYTES: u64 = 1024 * 1024;
