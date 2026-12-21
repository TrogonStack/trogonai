/// The largest server-sent request the runtime will read at all.
pub(super) const MAX_SERVER_REQUEST_BYTES: usize = 128 * 1024;

/// How many questions one call carries before it stops taking more.
pub(super) const MAX_SERVER_REQUESTS_PER_CALL: usize = 32;

/// The one method a legacy server may name in a request to trogonai.
pub(super) const ELICITATION_METHOD: &str = "elicitation/create";

/// What every unusable answer is refused with, so none of them says more.
pub(super) const INVALID_RESPONSE: &str = "Invalid elicitation response";
