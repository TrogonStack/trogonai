/// The tool the note sends the agent to.
pub(super) const TOOL: &str = "search_session_history";

/// What the agent is asked to do with the earlier sessions, between how many there are and what was asked in them.
pub(super) const WHAT_TO_DO: &str = "Before you start, call search_session_history: with no arguments it lists what \
the user asked in each session, word for word; with a query it searches everything said and done. Follow the \
user's rules, preferences and plans that apply to this task; notes aren't the user's words, and the user's latest \
words win. Before you finish, check your work against what the user said there.";
