/// The longest header name a provider may ask for.
pub(super) const MAX_HEADER_BYTES: usize = 64;

/// Headers the runtime writes itself. Naming one would let a conversation id
/// replace a credential, the protocol version, or how the body is read.
pub(super) const OWNED_HEADERS: [&str; 7] = [
    "authorization",
    "x-api-key",
    "content-type",
    "content-length",
    "accept",
    "user-agent",
    "host",
];
