/// How much of a response frame is envelope rather than payload.
///
/// A cap on a frame is a cap on what the payload may weigh, so the envelope is
/// budgeted separately instead of eating into it.
pub const MCP_RESPONSE_FRAME_OVERHEAD_BYTES: usize = 16 * 1024;

/// The most a discovery response may weigh.
pub const MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES: usize = 1024 * 1024;

/// The most a single subscription event may weigh.
pub const MCP_SUBSCRIPTION_EVENT_CAP_BYTES: usize = 64 * 1024;

/// The most a resource, prompt or completion response may weigh.
///
/// Feature responses carry resource bodies, so they are allowed far more room
/// than a discovery listing that only carries names.
pub const MCP_FEATURE_RESPONSE_FRAME_CAP_BYTES: usize = 4 * 1024 * 1024;

/// How many resource reads are remembered before the oldest is forgotten.
pub const MAX_RESOURCE_READ_CACHE_ENTRIES: usize = 64;

/// The JSON-RPC error code for a client capability the server had to have.
pub const MISSING_REQUIRED_CLIENT_CAPABILITY_CODE: i64 = -32021;

/// How many results a search over MCP tools hands back when nobody said.
pub const DEFAULT_MCP_SEARCH_LIMIT: usize = 8;

/// The most results a search over MCP tools will hand back.
pub const MAX_MCP_SEARCH_LIMIT: usize = 20;

/// The most tags one MCP tool may carry into the search index.
pub const MAX_MCP_TOOL_TAGS: usize = 16;

/// How much of a server's instructions is searchable.
///
/// This mirrors the default of the `mcp_server_instructions_bytes` context
/// limit. The limit itself is resolved from configuration, which sits above
/// this crate in the dependency graph, so the default is written down here and
/// checked against configuration by a test that can see both.
pub const MCP_SERVER_INSTRUCTION_SEARCH_BYTES: usize = 2 * 1024;

/// How much of one tool's description is indexed for search.
pub const MCP_TOOL_DESCRIPTION_SEARCH_BYTES: usize = 2 * 1024;

/// How large one tool's schema may be when a search selects it for the model.
pub const MCP_TOOL_SCHEMA_SEARCH_BYTES: usize = 4 * 1024;

/// How large one selected schema may be before a search stops loading more.
///
/// Mirrors the default of the `mcp_selected_schema_bytes` context limit, which
/// configuration resolves above this crate.
pub const DEFAULT_MCP_SELECTED_SCHEMA_BYTES: usize = 64 * 1024;

/// How many callers may be waiting on a legacy URL completion at once.
pub const MAX_PENDING_LEGACY_URL_WAITERS: usize = 32;

/// How many completions may arrive before their waiter, per window.
pub const MAX_EARLY_LEGACY_URL_COMPLETIONS_PER_WINDOW: usize = 64;

/// How many legacy URL completion candidates are held at once.
pub const MAX_LEGACY_URL_COMPLETION_CANDIDATES: usize = 1024;

/// How many legacy URL completion windows are held at once.
pub const MAX_LEGACY_URL_COMPLETION_WINDOWS: usize = 32;

/// How long a completion that arrived before its waiter is kept.
pub const EARLY_LEGACY_URL_COMPLETION_TTL_MS: i64 = 10 * 60 * 1000;
