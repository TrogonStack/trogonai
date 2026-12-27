use std::time::Duration;

/// How long a command a program runs is given when neither its call nor its
/// tool says.
///
/// A direct call without a timeout waits a few minutes and then leaves the
/// command running for the model to come back to. A program cannot come back,
/// so its command is ended instead, after long enough for a large build or test
/// suite.
pub const DEFAULT_SCRIPT_COMMAND_TIMEOUT: Duration = Duration::from_secs(600);

/// The longest a program may give one command, which with the number of calls it
/// may make bounds how long a program can run.
pub const MAX_SCRIPT_COMMAND_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
