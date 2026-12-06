use std::time::Duration;

pub(crate) const MAX_PROVIDERS: usize = 32;

pub(crate) const MAX_MODELS: usize = 256;

pub(crate) const MAX_URL_BYTES: usize = 2048;

pub(crate) const MAX_ENV_BYTES: usize = 128;

pub(crate) const MAX_JSON_BYTES: usize = 1024 * 1024;

pub(crate) const MAX_REASONING_EFFORTS: usize = 16;

/// Enough for a few pinned models and a catch-all router behind them; a longer
/// chain only lengthens how long one failing request takes to fail.
pub(crate) const MAX_FALLBACK_MODELS: usize = 8;

/// Ten minutes: longer than any per-minute window a provider enforces.
pub(crate) const MAX_REQUEST_INTERVAL: Duration = Duration::from_secs(10 * 60);

pub(crate) const CHAT_PROTOCOL: &str = "openai-chat-completions";

pub(crate) const ANTHROPIC_PROTOCOL: &str = "anthropic-messages";

pub(crate) const RESPONSES_PROTOCOL: &str = "openai-responses";

/// The longest provider id the registry accepts.
pub const MAX_ID_BYTES: usize = 64;

/// The longest model id the registry accepts.
pub const MAX_MODEL_BYTES: usize = 1024;

/// The id of the built-in Anthropic provider.
pub const ANTHROPIC_PROVIDER_ID: &str = "anthropic";

/// The environment variable the built-in Anthropic provider reads its key from.
pub const ANTHROPIC_API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// The id of the built-in OpenRouter provider.
pub const OPENROUTER_PROVIDER_ID: &str = "openrouter";

/// The environment variable the built-in OpenRouter provider reads its key from.
pub const OPENROUTER_API_KEY_ENV: &str = "OPENROUTER_API_KEY";

/// The model the built-in OpenRouter provider uses until the profile saves one:
/// a router that picks a free, tool-capable model for each request.
pub const OPENROUTER_FREE_MODEL: &str = "openrouter/free";

/// The id of the built-in OpenCode pay-as-you-go provider.
pub const OPENCODE_PROVIDER_ID: &str = "opencode";

/// The id of the built-in OpenCode Go subscription provider.
pub const OPENCODE_GO_PROVIDER_ID: &str = "opencode-go";

/// The environment variable both built-in OpenCode providers read their key
/// from. One Console key serves pay-as-you-go and Go alike.
pub const OPENCODE_API_KEY_ENV: &str = "OPENCODE_API_KEY";

/// The header OpenCode reads a conversation's id from, to keep the
/// conversation on one upstream and reuse its prompt cache. Go requires it.
pub(crate) const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";
