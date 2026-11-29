/// The scopes the runtime asks for, and the only ones it has any use for.
///
/// The issuer supports exactly `openid`, `email`, `profile` and
/// `offline_access`, and silently drops anything else. The runtime needs an identity and
/// a refresh token, so it asks for those two. An earlier `use:ai-gateway` entry
/// was never a real scope: every grant dropped it and it bought nothing.
pub const DEFAULT_SCOPE: &str = "openid offline_access";

/// How often to poll when the issuer did not say.
///
/// RFC 8628's default.
pub(super) const DEFAULT_POLL_INTERVAL: i64 = 5;
