// Keep headroom for JSON escaping and inline media within the 8 MiB ACP frame.
pub(super) const MAX_HOSTED_RESULT_BYTES: usize = 512 * 1024;

// Reserve 64 KiB for translation under the gateway's 1 MiB request limit.
pub(super) const MAX_PICTURE_BODY_BYTES: usize = 960 * 1024;

// Leave room for event framing inside the Responses reducer's 32 MiB event limit.
pub(super) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

// Match the gateway's limit for a complete refusal body.
pub(super) const MAX_REFUSAL_BYTES: usize = 64 * 1024;
