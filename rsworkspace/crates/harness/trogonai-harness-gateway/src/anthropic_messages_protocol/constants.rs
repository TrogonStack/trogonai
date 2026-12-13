/// The beta that lets a request ask for unverifiable thinking to be dropped.
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// The beta that lets a request name a model to answer what a safety
/// classifier declined.
pub const SERVER_SIDE_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// What a request asks for when the model's metadata names no output cap.
///
/// The API requires `max_tokens`. This is large enough for a long streamed
/// answer and inside every current model's cap.
pub const DEFAULT_MAX_TOKENS: u32 = 64_000;

pub(super) const MAX_NAME_BYTES: usize = 128;

/// What an empty failed result is sent as: the API refuses an error result
/// with no content.
pub(super) const EMPTY_ERROR_RESULT: &str = "(no output)";

/// The API's tool search tool: the model looks up deferred tools by regular expression, and the
/// API loads the ones it finds. Every model that thinks adaptively has it, under no beta.
pub(super) const TOOL_SEARCH_TYPE: &str = "tool_search_tool_regex_20251119";

/// The name the tool search tool is declared under.
pub(super) const TOOL_SEARCH_NAME: &str = "tool_search_tool_regex";

/// Tools sent with `defer_loading` when the model can search for them: rarely used, so they stay
/// out of the context until the model looks for them. `shell` and the other everyday tools are
/// never listed here.
pub(super) const DEFERRED_TOOLS: [&str; 1] = [trogonai_harness_types::command_tool::SHELL_SESSION_TOOL_NAME];
