/// Environment variable overriding the Codex responses URL in end-to-end runs.
pub const RESPONSES_URL_ENV: &str = "TROGONAI_AGENT_E2E_OPENAI_CODEX_RESPONSES_URL";

/// Default Codex responses endpoint.
pub const DEFAULT_RESPONSES_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";

/// How much of a Codex error body the runtime reads before stopping.
pub const MAX_ERROR_BODY_BYTES: usize = 1024 * 1024;

/// The largest single SSE line Codex may assemble.
pub const MAX_SSE_LINE_BYTES: usize = 32 * 1024 * 1024;

/// The largest total SSE payload one Codex turn may carry.
pub const MAX_SSE_AGGREGATE_BYTES: usize = 64 * 1024 * 1024;

/// The most SSE events one Codex turn may process.
pub const MAX_SSE_EVENTS: usize = 100_000;

/// The most tool calls one Codex assistant message may carry.
pub const MAX_TOOL_CALLS: usize = 128;

/// The longest tool identity Codex accepts on the wire.
pub const MAX_TOOL_IDENTITY_BYTES: usize = 1024;

/// The largest arguments document one Codex call may carry.
pub const MAX_TOOL_ARGUMENTS_BYTES: usize = 4 * 1024 * 1024;

/// The largest provider replay blob one Codex message may carry.
pub const MAX_PROVIDER_STATE_BYTES: usize = 4 * 1024 * 1024;

/// The read buffer size while Codex SSE is consumed.
pub const TRANSFER_BUFFER_BYTES: usize = 256 * 1024;

/// The agent stream bundle Codex registers at launch.
///
/// Replay projection uses [`crate::responses_protocol::select_replay_parts`].
pub const AGENT_STREAM_PROVIDER_NAME: &str = "openai_codex_responses";
