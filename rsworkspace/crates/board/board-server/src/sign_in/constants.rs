use std::time::Duration;

pub(crate) const AUTH_MODE: &str = "BOARD_AUTH_MODE";
pub(crate) const TRUSTED_PROXY: &str = "trusted-proxy";
pub(crate) const OIDC: &str = "oidc";
pub(crate) const ISSUER: &str = "BOARD_OIDC_ISSUER";
pub(crate) const AUDIENCE: &str = "BOARD_OIDC_AUDIENCE";
pub(crate) const PUBLIC_URL: &str = "BOARD_PUBLIC_URL";
pub(crate) const CLIENT_ID: &str = "BOARD_OIDC_CLIENT_ID";
pub(crate) const CLIENT_SECRET_FILE: &str = "BOARD_OIDC_CLIENT_SECRET_FILE";
pub(crate) const SESSION_LIFETIME_SECS: &str = "BOARD_SESSION_LIFETIME_SECS";
pub(crate) const TOKEN_AUTH_METHOD: &str = "BOARD_OIDC_TOKEN_AUTH_METHOD";
/// Lets a local development gateway without browser sign-in offer a field for pasting a bearer token (ADR 0018).
pub(crate) const BROWSER_TOKEN_ENTRY: &str = "BOARD_BROWSER_TOKEN_ENTRY";
/// The one value that turns token entry on.
pub(crate) const LOCAL_DEVELOPMENT: &str = "local-development";

/// The `token_endpoint_auth_methods_supported` names Board can authenticate with.
pub(crate) const CLIENT_SECRET_BASIC: &str = "client_secret_basic";
pub(crate) const CLIENT_SECRET_POST: &str = "client_secret_post";

pub(crate) const LOGIN_PATH: &str = "/auth/login";
pub(crate) const CALLBACK_PATH: &str = "/auth/callback";
pub(crate) const LOGOUT_PATH: &str = "/auth/logout";
pub(crate) const SESSION_PATH: &str = "/auth/session";
/// Routes under this prefix belong to sign-in itself and are never a return destination.
pub(crate) const AUTH_PREFIX: &str = "/auth/";
pub(crate) const DEFAULT_RETURN_TO: &str = "/board";
pub(crate) const MAX_RETURN_TO_LENGTH: usize = 2048;

pub(crate) const SESSION_COOKIE: &str = "__Host-board_session";
pub(crate) const TRANSACTION_COOKIE: &str = "__Host-board_sign_in";

pub(crate) const SESSIONS_BUCKET: &str = "board-browser-sessions";
/// Prefix of the key that marks a session as replaced by a sign-in. Session keys are bare hex digests and never hold
/// a `.`, so a marker can neither collide with a session nor be read as one.
pub(crate) const REPLACED_KEY_PREFIX: &str = "replaced.";
pub(crate) const TRANSACTIONS_BUCKET: &str = "board-sign-in-transactions";

/// How long a browser has to come back from the IdP before the sign-in is abandoned.
pub(crate) const TRANSACTION_LIFETIME: Duration = Duration::from_secs(600);
pub(crate) const DEFAULT_SESSION_LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);
pub(crate) const MIN_SESSION_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// The sessions bucket keeps no record longer than this, whatever lifetime is configured.
pub(crate) const MAX_SESSION_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// What `Retry-After` tells a browser while sign-in waits for the IdP or the session store.
pub(crate) const UNAVAILABLE_RETRY_AFTER_SECS: &str = "5";
/// The first wait before reaching the IdP and the session store again; it doubles up to the ceiling.
pub(crate) const SETUP_RETRY_INITIAL: Duration = Duration::from_secs(1);
pub(crate) const SETUP_RETRY_CEILING: Duration = Duration::from_secs(60);

pub(crate) const OUTBOUND_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Random bytes behind every state, nonce, verifier, binding and session id.
pub(crate) const ENTROPY_BYTES: usize = 32;
/// Bytes of the state digest that name its transaction cookie.
pub(crate) const COOKIE_TAG_BYTES: usize = 8;
/// Bytes of the session digest a page echoes back to say which session it acts for.
pub(crate) const SESSION_TAG_BYTES: usize = 8;
/// The request header carrying that echo.
pub(crate) const SESSION_TAG_HEADER: &str = "board-session";

/// Domain separation for the keyed digest of the transaction cookie.
pub(crate) const BINDING_CONTEXT: &[u8] = b"trogonai board sign-in browser binding v1\0";
