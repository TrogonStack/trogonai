//! Constants for the `ask::agent_deps` module.

/// Name the ask user question tool registers under.
pub(super) const ASK_USER_QUESTION_TOOL: &str = "ask_user_question";

/// The longest a transcript preview of an `ask_user_question` call keeps.
pub(super) const MAX_QUESTION_TEXT_BYTES: usize = 256;
