pub(super) const MAX_AUTHORIZATION_URL_LEN: usize = 16 * 1024;
pub(super) const MAX_DISCOVERY_METADATA_LEN: usize = 64 * 1024;
pub(super) const MAX_ENVIRONMENT_LEN: usize = 128;
pub(super) const MAX_STATE_LEN: usize = 4096;
pub(super) const MAX_FIXED_PARAMETERS: usize = 32;
pub(super) const MAX_FIXED_PARAMETER_VALUE_LEN: usize = 1024;
pub(super) const S256: &str = "S256";
pub(super) const RESERVED_AUTHORIZATION_PARAMETERS: &[&str] = &[
    "access_token",
    "assertion",
    "authorization_details",
    "client_assertion",
    "client_assertion_type",
    "client_id",
    "client_secret",
    "code",
    "code_challenge",
    "code_challenge_method",
    "code_verifier",
    "grant_type",
    "id_token_hint",
    "login_hint",
    "nonce",
    "password",
    "redirect_uri",
    "refresh_token",
    "request",
    "request_uri",
    "resource",
    "response_mode",
    "response_type",
    "scope",
    "state",
    "token",
    "username",
];
