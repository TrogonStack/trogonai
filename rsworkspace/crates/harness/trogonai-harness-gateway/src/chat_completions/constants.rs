/// What a chat template that allows one leading system message says when it
/// is sent more than one. Qwen's template raises exactly this.
pub(super) const SYSTEM_MESSAGE_PLACEMENT_NEEDLE: &str = "System message must be at the beginning";

/// A rate limit asking for longer than this is a quota window, such as a
/// daily cap, rather than a request that came too soon.
///
/// The turn pauses on such a refusal (`PAUSE_RETRY_AFTER` in the agent's
/// recovery policy, which this must match). Spacing later requests would not
/// lift the quota, only slow the next run once it has.
pub(super) const QUOTA_WINDOW_SECONDS: u64 = 5 * 60;
