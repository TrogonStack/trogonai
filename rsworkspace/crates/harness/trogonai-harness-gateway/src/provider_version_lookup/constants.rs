use std::time::Duration;

/// How long one provider version lookup may run.
pub const VERSION_LOOKUP_TIMEOUT: Duration = Duration::from_millis(3_000);

/// The most of a version answer the runtime will read.
pub(super) const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// What a trace line from this module is filed under.
pub(super) const TRACE_SCOPE: &str = "models";

/// Environment variable overriding the Codex client version in end-to-end runs.
pub const CODEX_CLIENT_VERSION_ENV: &str = "TROGONAI_AGENT_E2E_CODEX_CLIENT_VERSION";

/// Environment variable overriding the Grok client version in end-to-end runs.
pub const GROK_CLIENT_VERSION_ENV: &str = "TROGONAI_AGENT_E2E_GROK_CLIENT_VERSION";

/// Environment variable overriding the Codex version lookup URL in end-to-end runs.
pub const CODEX_VERSION_URL_ENV: &str = "TROGONAI_AGENT_E2E_CODEX_VERSION_URL";

/// Environment variable overriding the Grok version lookup URL in end-to-end runs.
pub const GROK_VERSION_URL_ENV: &str = "TROGONAI_AGENT_E2E_GROK_VERSION_URL";
