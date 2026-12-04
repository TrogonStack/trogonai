/// Environment variable overriding the Grok responses URL in end-to-end runs.
pub const RESPONSES_URL_ENV: &str = "TROGONAI_AGENT_E2E_XAI_GROK_RESPONSES_URL";

/// Default Grok responses endpoint.
pub const DEFAULT_RESPONSES_ENDPOINT: &str = "https://cli-chat-proxy.grok.com/v1/responses";

/// The model every Grok permission review is put to.
pub const REVIEWER_MODEL: &str = "grok-4.5";

/// How much of a Grok error body the runtime reads before stopping.
pub const MAX_ERROR_BODY_BYTES: usize = 256 * 1024;

/// The largest single SSE line Grok may assemble.
pub const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;

/// The largest total SSE payload one Grok turn may carry.
pub const MAX_SSE_AGGREGATE_BYTES: usize = 64 * 1024 * 1024;

/// The most SSE events one Grok turn may process.
pub const MAX_SSE_EVENTS: usize = 100_000;

/// The most tool calls one Grok assistant message may carry.
pub const MAX_TOOL_CALLS: usize = 128;

/// The longest tool identity Grok accepts on the wire.
pub const MAX_TOOL_IDENTITY_BYTES: usize = 1024;

/// The largest arguments document one Grok call may carry.
pub const MAX_TOOL_ARGUMENTS_BYTES: usize = 4 * 1024 * 1024;

/// The largest provider replay blob one Grok message may carry.
pub const MAX_PROVIDER_STATE_BYTES: usize = 4 * 1024 * 1024;

/// The read buffer size while Grok SSE is consumed.
pub const TRANSFER_BUFFER_BYTES: usize = 256 * 1024;

/// The agent stream bundle Grok registers at launch.
pub const AGENT_STREAM_PROVIDER_NAME: &str = "xai_grok_responses";
