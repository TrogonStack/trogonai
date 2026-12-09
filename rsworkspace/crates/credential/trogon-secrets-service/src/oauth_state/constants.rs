/// The only state-token format this adapter mints and accepts.
pub const OAUTH_STATE_TOKEN_VERSION: u8 = 1;

/// ADR#0094's ten-minute state lifetime.
pub const OAUTH_STATE_MAX_LIFETIME_SECONDS: i64 = 600;

/// The only purpose an OAuth state key may carry.
///
/// This is a local typed label for the state-signing key ring, not a
/// KeyManagement registration: ADR#0094 keeps platform control-plane state
/// outside KeyManagement purposes.
pub const OAUTH_STATE_KEY_PURPOSE: &str = "oauth-state-signing";

pub(super) const TOKEN_DOMAIN: &[u8] = b"trogon/oauth-state/v1";

pub(super) const KEY_LEN: usize = 32;

pub(super) const TAG_LEN: usize = 32;

pub(super) const MAX_ATTEMPT_ID_LEN: usize = 256;

pub(super) const MAX_NONCE_ID_LEN: usize = 256;

pub(super) const MAX_ENVIRONMENT_LEN: usize = 128;

pub(super) const MAX_CALLBACK_HOST_LEN: usize = 255;

pub(super) const MAX_STATE_LEN: usize = 4096;
