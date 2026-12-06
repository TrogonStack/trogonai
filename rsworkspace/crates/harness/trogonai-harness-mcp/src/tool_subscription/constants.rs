/// The largest notification frame a listener will read.
pub const NOTIFICATION_FRAME_LIMIT: usize = 64 * 1024;

/// The key a subscription id travels under.
pub(super) const SUBSCRIPTION_ID_KEY: &str = "io.modelcontextprotocol/subscriptionId";

pub(super) const TEXT_SERIALIZE_CANNOT_FAIL: &str = "serializing text as a JSON string cannot fail";
