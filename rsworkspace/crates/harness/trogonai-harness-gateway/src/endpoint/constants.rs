/// The gateway origin the runtime uses when nothing overrides it.
pub const DEFAULT_ORIGIN: &str = "https://ai-gateway.vercel.sh";

/// The environment variable that may redirect the runtime at a local gateway.
pub const BASE_URL_ENV: &str = "TROGONAI_AGENT_GATEWAY_BASE_URL";

/// The environment variable that may redirect only the turn at a local gateway.
pub const CHAT_URL_ENV: &str = "TROGONAI_AGENT_GATEWAY_CHAT_URL";
