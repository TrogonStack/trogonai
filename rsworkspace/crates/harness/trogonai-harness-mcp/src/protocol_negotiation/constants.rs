/// The MCP revision the runtime falls back to when nothing newer is on offer.
pub const LEGACY_PROTOCOL_VERSION: &str = "2024-11-05";

/// The MCP revision dated `2025-03-26`.
pub const LEGACY_2025_03_PROTOCOL_VERSION: &str = "2025-03-26";

/// The MCP revision dated `2025-06-18`.
pub const LEGACY_2025_06_PROTOCOL_VERSION: &str = "2025-06-18";

/// The MCP revision dated `2025-11-25`.
pub const LEGACY_2025_11_PROTOCOL_VERSION: &str = "2025-11-25";

/// The revision the runtime asks for first.
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";

/// The environment variable that pins which protocol the runtime opens with.
pub const PROTOCOL_VERSION_ENVIRONMENT: &str = "TROGONAI_AGENT_MCP_PROTOCOL_VERSION";

/// The JSON-RPC error code a server uses to refuse the version it was offered.
pub const UNSUPPORTED_PROTOCOL_VERSION_CODE: i64 = -32022;

pub(super) const MISSING_REQUIRED_CLIENT_CAPABILITY_CODE: i64 = -32021;

pub(super) const INVALID_PARAMS_CODE: i64 = -32602;
