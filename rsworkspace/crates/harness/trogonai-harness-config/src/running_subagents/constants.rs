use super::MaxRunningSubagents;

/// The cap a root runs under when nobody set one.
///
/// Eight matches how many subagent calls one tool batch runs at once, so a
/// full batch of `request.run` calls is never refused by this cap on its own.
pub const DEFAULT_RUNNING_SUBAGENTS: MaxRunningSubagents = MaxRunningSubagents::from_count(8);
