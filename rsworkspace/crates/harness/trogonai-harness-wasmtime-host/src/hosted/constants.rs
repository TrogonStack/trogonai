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
