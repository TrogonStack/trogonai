/// The only issuer a release build signs in to.
pub const ISSUER: &str = "https://vercel.com";

/// The variable naming a different OAuth client to sign in as.
pub const CLIENT_ID_VARIABLE: &str = "TROGONAI_AGENT_OAUTH_CLIENT_ID";

/// The OAuth client the runtime is registered as.
pub const DEFAULT_CLIENT_ID: &str = "cl_zzh5hiOZbwJ9bfqEcYqPIJv3TaPaEYL0";

/// The variable pointing sign-in at a local issuer, for end-to-end tests.
pub const E2E_ISSUER_VARIABLE: &str = "TROGONAI_AGENT_E2E_OAUTH_ISSUER_URL";

/// The record format this build reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

/// How much of an auth file is worth reading.
///
/// A record larger than this is not a record the runtime wrote.
pub const MAX_AUTH_FILE_BYTES: usize = 64 * 1024;

/// How long before an access token expires it is treated as expired.
///
/// A token that is about to run out is renewed rather than spent, because a
/// request started inside the window would arrive after it.
pub(super) const EXPIRY_SKEW: i64 = 60 * 1000;

/// The hosts that mean "this machine".
pub(super) const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
