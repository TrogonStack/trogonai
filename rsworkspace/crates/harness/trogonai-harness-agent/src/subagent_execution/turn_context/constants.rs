/// How many turns of history the fixture's turn keeps.
///
/// The same number the tests in this file use. Nothing reached through
/// [`RunningTurn::with_turn`] so far depends on it, and a fixture that
/// picked a different one would be a second answer to a question this file
/// has already answered once.
pub(crate) const MAX_HISTORY_TURNS: usize = 8;

/// The name the fixture's session is opened under.
pub(crate) const SESSION: &str = "child";

/// The session the fixture's child hangs off.
///
/// Opened and held rather than only named: the ancestry walk reads the
/// root's directory, and a root that is not there is refused before the
/// walk reaches the authority a test is asking about, which would make the
/// refusal look like the answer.
pub(crate) const PARENT: &str = "parent";
