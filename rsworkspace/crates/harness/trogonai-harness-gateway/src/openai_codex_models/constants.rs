use std::time::Duration;

pub(super) const MAX_CATALOG_MODELS: usize = 128;

pub(super) const MAX_MODEL_ID_BYTES: usize = 1024;

pub(super) const MAX_CATALOG_BYTES: usize = 4 * 1024 * 1024;

pub(super) const FETCH_TIMEOUT: Duration = Duration::from_millis(30_000);

pub(super) const DEFAULT_MODELS_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/models";

/// Environment variable overriding the Codex models URL in end-to-end runs.
pub const CODEX_MODELS_URL_ENV: &str = "TROGONAI_AGENT_E2E_OPENAI_CODEX_MODELS_URL";

/// The model the Codex permission reviewer must appear in every catalog.
pub const REVIEWER_MODEL: &str = "gpt-5.6-luna";

/// Fixed catalog-backed fast model used for Codex session title generation.
///
/// This is deliberately a separate policy constant from [`REVIEWER_MODEL`] so
/// either model can move independently.
pub const TITLE_MODEL: &str = "gpt-5.6-luna";
