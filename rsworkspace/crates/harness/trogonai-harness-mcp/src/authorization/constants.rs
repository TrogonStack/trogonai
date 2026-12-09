use super::Duration;

/// How long one request to an OAuth endpoint may take.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a wait looks at whether the caller has given up.
pub(super) const CANCEL_POLL: Duration = Duration::from_millis(5);

/// Where an automated run tells the authorization server to redirect.
///
/// Nothing listens there. An automated grant answers with the redirect itself
/// rather than following it, so the address only has to be one the
/// authorization server will accept as this client's.
pub const AUTOMATED_REDIRECT_URI: &str = "http://localhost:3000/callback";

/// How long a person has to finish authorizing in their browser.
pub const INTERACTIVE_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The path a browser is sent back to once the grant has been made.
pub(super) const CALLBACK_PATH: &str = "/callback";

/// What the browser is shown once the grant has arrived.
pub(super) const ACKNOWLEDGEMENT: &str = "Authorization received. You can return to trogonai now.";

/// The token endpoint errors that refuse a renewal for good: a grant or client
/// the server no longer accepts, and Slack's name for a dead refresh token.
pub(super) const DEAD_GRANT_ERRORS: [&str; 4] = [
    "invalid_grant",
    "invalid_client",
    "unauthorized_client",
    "invalid_refresh_token",
];

/// Why writing the client registration request cannot fail.
pub(super) const SERIALIZE_CANNOT_FAIL: &str = "serializing a client registration request cannot fail";

/// The RFC 7523 grant type a workload authorization grant is sent with.
pub(super) const JWT_BEARER_GRANT: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// Environment variable the grant command reads its audience from.
pub(super) const WAG_AUDIENCE_VARIABLE: &str = "WAG_AUDIENCE";

/// How long the grant command may take.
pub(super) const GRANT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
