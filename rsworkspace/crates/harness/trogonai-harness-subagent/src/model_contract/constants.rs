pub(super) const REQUEST_DOMAIN: &[u8] = b"trogonai.subagent.request.v1\0";

/// What a caller is told when a steering child is still running.
pub const STEERING_PENDING_RESULT: &str = "The subagent is still running. Handle the user's steering now. Its result will arrive automatically; do not delegate again to poll for it.";

/// Catalog candidates surfaced for ambiguous or unknown model overrides.
pub const MAX_MODEL_MATCH_CANDIDATES: usize = 4;
