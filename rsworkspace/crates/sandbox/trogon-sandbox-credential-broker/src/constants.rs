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
