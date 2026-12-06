pub(super) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";

pub(super) const TEXT_SERIALIZE_CANNOT_FAIL: &str = "serializing text as a JSON string cannot fail";

/// The `_meta` key a `tools/call` request's idempotency key is sent under.
pub(super) const IDEMPOTENCY_KEY_META: &str = "live.trogon/idempotencyKey";
