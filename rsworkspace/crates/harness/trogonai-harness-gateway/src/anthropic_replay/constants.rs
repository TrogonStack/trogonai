/// The replay document key that marks this route's grammar.
///
/// The chat-completions grammar rejects unknown keys, so one document parses
/// under exactly one grammar and the route can be read from the document.
pub const REPLAY_FIELD: &str = "anthropic_messages";
