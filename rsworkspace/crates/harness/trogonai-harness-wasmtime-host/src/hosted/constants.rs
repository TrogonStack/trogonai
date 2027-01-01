//! Limits for the hosted guest's host.

/// The checkpoint whose answer approves one model request.
pub(super) const MODEL_CHECKPOINT: &str = "_libtrogonai/before_model_call";

/// Matches the ACP frame limit. A longer line cannot approve anything.
pub(super) const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Prompts a client may send before the guest settles the first. Later ones are
/// not tracked, so they cannot be approved.
pub(super) const MAX_WAITING_PROMPTS: usize = 16;

/// Above the gateway's own request limit, below what a guest could use to
/// exhaust the host.
pub(super) const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// What the harness sends to a model besides the credential and the session
/// header its definition names.
pub(super) const REQUEST_HEADERS: [&str; 5] = [
    "accept",
    "anthropic-beta",
    "anthropic-version",
    "content-type",
    "user-agent",
];

/// Yield often enough to poll the deadline even if the guest never calls an import.
pub(super) const FUEL_PER_YIELD: u64 = 1_000_000;

/// A launcher-selected hook needs every event wired into its ACP guest.
pub(super) const HOSTED_HOOKS: &str = "trogonstack:trogonai/hosted-hooks@0.1.0";

pub(super) const HOOK_METHODS: [&str; 6] = [
    "events",
    "turn-start",
    "prepare-request",
    "pre-tool-use",
    "stop",
    "post-turn-end",
];

pub(super) const HOSTED_POLICY: &str = "trogonstack:trogonai/hosted-policy@0.1.0";
pub(super) const HOSTED_CONTEXT_POLICY: &str = "trogonstack:trogonai/hosted-context-policy@0.1.0";
pub(super) const HOSTED_POLICY_CONFIG: &str = "trogonstack:trogonai/hosted-policy-config@0.1.0";
pub(super) const POLICY_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const POLICY_FUEL: u64 = 1_000_000;
pub(super) const POLICY_HOSTCALL_FUEL: usize = 1024 * 1024;
