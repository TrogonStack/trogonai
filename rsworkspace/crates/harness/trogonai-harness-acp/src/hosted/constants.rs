// Keep headroom for JSON escaping and inline media within the 8 MiB ACP frame.
pub(super) const MAX_HOSTED_RESULT_BYTES: usize = 512 * 1024;

// Reserve 64 KiB for translation under the gateway's 1 MiB request limit.
pub(super) const MAX_PICTURE_BODY_BYTES: usize = 960 * 1024;

// Leave room for event framing inside the Responses reducer's 32 MiB event limit.
pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

// Match the gateway's limit for a complete refusal body.
pub(super) const MAX_REFUSAL_BYTES: usize = 64 * 1024;

/// Maximum UTF-8 bytes accepted for a hosted compaction summary.
pub const MAX_POLICY_SUMMARY_BYTES: usize = 4 * 1024;

/// Maximum host-estimated tokens accepted for a hosted compaction summary.
pub const MAX_POLICY_SUMMARY_TOKENS: usize = 1024;

/// Maximum active complete exchanges offered to a hosted context policy.
pub const MAX_POLICY_EXCHANGES: usize = 512;

/// Maximum distinct tool names reported per exchange to a hosted context policy.
pub const MAX_EXCHANGE_TOOL_NAMES: usize = 8;

/// Maximum UTF-8 bytes per optional user or assistant excerpt passed to a policy.
pub const MAX_EXCHANGE_EXCERPT_BYTES: usize = 256;

/// Maximum exchanges that may carry optional text excerpts in one policy call.
pub const MAX_EXCERPT_EXCHANGES: usize = 32;

/// Host label prepended to every bounded compaction summary message.
pub const COMPACTION_SUMMARY_PREFIX: &str = "[Compacted history summary]\n";
