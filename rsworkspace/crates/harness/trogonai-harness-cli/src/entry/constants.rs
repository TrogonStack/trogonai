//! Constants for the `entry` module.

use std::time::Duration;
use trogonai_harness_mcp::elicitation::Capabilities as ElicitationCapabilities;

/// What the entry writes before the top-level help when the surface asked
/// for the interactive launch this build does not carry.
pub(crate) const INTERACTIVE_UNAVAILABLE_MESSAGE: &str =
    "trogonai-agent: the interactive terminal UI is the separate trogonai-tui binary; run \"trogonai-tui\"\n";

/// Path of the gateway model catalog endpoint.
pub const MODELS_PATH: &str = "/coding-agent/v1/models";

/// How many times the gateway client retries a request, as the entry config sets it.
pub const GATEWAY_RETRY_COUNT: usize = 3;

/// Directory names the list tool skips in a full entry config.
pub const IGNORED_LIST_ENTRIES: [&str; 8] = [
    ".git",
    ".zig-cache",
    "zig-out",
    "node_modules",
    ".next",
    "dist",
    "build",
    "coverage",
];

/// The commands `needsFullEntryConfig` builds the full config for.
pub(super) const FULL_CONFIG_COMMANDS: [&str; 4] = ["ask", "acp", "pr", "issue"];

pub(super) const HOSTED_PROXY_KEY_VARIABLE: &str = "TROGONAI_HOSTED_PROXY_KEY";

pub(super) const HOSTED_POLICY_VARIABLE: &str = "TROGONAI_HOSTED_POLICY_COMPONENT";
pub(super) const HOSTED_POLICY_EXCERPTS_VARIABLE: &str = "TROGONAI_HOSTED_POLICY_EXCERPTS";

/// Names the `hosted-acp` component a hosted launch runs its turn in.
pub(super) const HOSTED_COMPONENT_VARIABLE: &str = "TROGONAI_HOSTED_COMPONENT";

/// Only the release build can supply executable code to the hosted launcher.
#[cfg(trogonai_embedded_hosted_acp)]
#[allow(
    unsafe_code,
    reason = "the release precompiles the embedded guest from the same build"
)]
pub(super) const HOSTED_GUEST: Option<trogonai_harness_host_native::EmbeddedComponent<'static>> =
    Some(embedded_component!(
        "trogonai-hosted-acp",
        include_bytes!(env!("TROGONAI_EMBEDDED_HOSTED_ACP")),
        "trogonai-hosted-acp"
    ));

#[cfg(not(trogonai_embedded_hosted_acp))]
pub(super) const HOSTED_GUEST: Option<trogonai_harness_host_native::EmbeddedComponent<'static>> = None;

pub(super) const HOSTED_FUEL_VARIABLE: &str = "TROGONAI_HOSTED_COMPONENT_FUEL";
pub(super) const HOSTED_TIMEOUT_VARIABLE: &str = "TROGONAI_HOSTED_COMPONENT_TIMEOUT_MS";

pub(super) const BENCH_VARIABLE: &str = "TROGONAI_AGENT_BENCH";

pub(super) const VERCEL_OIDC_TOKEN_VARIABLE: &str = "VERCEL_OIDC_TOKEN";

pub(super) const VERCEL_TOKEN_VARIABLE: &str = "VERCEL_TOKEN";

pub(super) const COLUMNS_VARIABLE: &str = "COLUMNS";

/// Environment variable that, set to a non-empty value, turns off colored help output.
pub const NO_COLOR_VARIABLE: &str = "NO_COLOR";

pub(super) const TERM_VARIABLE: &str = "TERM";

pub(super) const DUMB_TERMINAL: &str = "dumb";

/// How long a turn's MCP call waits on a credential renewal before giving up on the server it
/// was reached for. Chosen to match the budget this crate's own tests already exercise this
/// seam with.
pub(super) const MCP_CREDENTIAL_BUDGET: Duration = Duration::from_secs(5);

pub(super) const USAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) const USAGE_CHATGPT_ORIGIN_ENV: &str = "TROGONAI_AGENT_E2E_CHATGPT_ORIGIN";

pub(super) const USAGE_GROK_ORIGIN_ENV: &str = "TROGONAI_AGENT_E2E_GROK_ORIGIN";

/// How long a recovery or migration waits for a commit already in flight.
///
/// Same value [`trogonai_harness_acp::native_sessions`]'s own `held_commit_wait` uses for
/// the same reason: this run does not hold the session, so a wait this short
/// only covers a commit that is already nearly done.
pub(super) const HELD_COMMIT_WAIT: Duration = Duration::from_millis(2000);

/// Whether this process carries the interactive application, as its binary
/// told [`main_with`]. Help and completions describe only what can run.
pub(super) static INTERACTIVE_AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// What an interactive run can answer an MCP server's questions with.
pub const INTERACTIVE_ELICITATION: ElicitationCapabilities = ElicitationCapabilities { form: true, url: true };

pub(super) const HOSTED_PROCESS_TIMEOUT: &str = "TROGONAI_HOSTED_PROCESS_TIMEOUT_MS";
pub(super) const HOSTED_PROCESS_DEFAULT_MS: u64 = 20 * 60 * 1_000;
