use std::time::Duration;

pub(super) const MAX_CATALOG_MODELS: usize = 128;

pub(super) const MAX_MODEL_ID_BYTES: usize = 256;

pub(super) const MAX_CATALOG_BYTES: usize = 1024 * 1024;

pub(super) const FETCH_TIMEOUT: Duration = Duration::from_millis(30_000);

pub(super) const DEFAULT_MODELS_ENDPOINT: &str = "https://cli-chat-proxy.grok.com/v1/models";

pub(super) const DEFAULT_MODALITIES_ENDPOINT: &str = "https://api.x.ai/v1/language-models";

/// Fixed model used for Grok session title generation.
pub const TITLE_MODEL: &str = "grok-4.5";

/// Environment variable overriding the Grok models URL in end-to-end runs.
pub const GROK_MODELS_URL_ENV: &str = "TROGONAI_AGENT_E2E_XAI_GROK_MODELS_URL";

/// Environment variable overriding the Grok modalities URL in end-to-end runs.
pub const GROK_MODALITIES_URL_ENV: &str = "TROGONAI_AGENT_E2E_XAI_GROK_MODALITIES_URL";
