use std::time::Duration;

/// Length of the nonce that accompanies every ciphertext, in bytes.
pub const NONCE_LEN: usize = 12;

pub(crate) const KEY_LEN: usize = 32;

pub(crate) const RETENTION: Duration = Duration::from_secs(60 * 60 * 24 * 365);

pub(crate) const ISSUE_PREFIX: &str = "sandbox.credentials.issue.";
pub(crate) const REVOKE_SUBJECT: &str = "sandbox.credentials.revoke.>";
pub(crate) const ROTATE_PREFIX: &str = "sandbox.credentials.rotate.";
pub(crate) const GRANT_PREFIX: &str = "sandbox.credentials.grant.";
pub(crate) const GRANT_SUBJECT: &str = "sandbox.credentials.grant.>";
pub(crate) const ISSUE_SUBJECT: &str = "sandbox.credentials.issue.>";
pub(crate) const ROTATE_SUBJECT: &str = "sandbox.credentials.rotate.>";

pub(crate) const PULL_SECRET_PREFIX: &str = "pull_secret.";

/// How many times a commit retries after losing a race for the same lease.
pub(crate) const DEFAULT_COMMIT_ATTEMPTS: usize = 8;

/// Longest a grant request's JWT-SVID may still be valid for. SPIRE mints it per request when the agent's entry sets
/// `jwt_svid_include_jti`; set the entry's `jwt_svid_ttl` to this or less.
pub(crate) const ATTESTATION_MAX_LIFETIME: Duration = Duration::from_secs(60);

/// Clock skew tolerated when checking a grant request's JWT-SVID.
pub(crate) const ATTESTATION_LEEWAY: Duration = Duration::from_secs(5);

/// Most JWT-SVIDs the replay cache holds at once. Past it, new grant requests are refused until tokens expire.
pub(crate) const MAX_SEEN_WORKLOAD_IDENTITIES: usize = 65_536;

/// How often each grant registration scope's live snapshot is read again.
pub(crate) const REGISTRATION_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Longest one read of a live registration snapshot may take before the scope is withdrawn.
pub(crate) const REGISTRATION_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
