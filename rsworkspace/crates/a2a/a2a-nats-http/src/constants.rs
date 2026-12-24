use axum::http::HeaderName;

pub const A2A_VERSION_HEADER: HeaderName = HeaderName::from_static("a2a-version");
pub const A2A_EXTENSIONS_HEADER: HeaderName = HeaderName::from_static("a2a-extensions");
pub const A2A_MEDIA_TYPE: &str = "application/a2a+json";

/// A2A protocol version (`Major.Minor`) this server speaks.
pub const DEFAULT_A2A_VERSION: &str = a2a::VERSION;

/// Version an absent or empty `A2A-Version` stands for (spec §3.6.2).
pub const UNVERSIONED_A2A_VERSION: &str = "0.3";

/// JSON-RPC binding endpoint.
pub const JSONRPC_PATH: &str = "/";

/// Well-known agent card discovery URI (spec §14.3).
pub const AGENT_CARD_PATH: &str = "/.well-known/agent-card.json";

pub(crate) const DEFAULT_BIND: &str = "0.0.0.0:8080";
pub(crate) const ENV_HTTP_BIND: &str = "A2A_HTTP_BIND";
pub(crate) const ENV_AGENT_ID: &str = "A2A_AGENT_ID";
pub(crate) const ENV_USE_GATEWAY: &str = "A2A_USE_GATEWAY";
