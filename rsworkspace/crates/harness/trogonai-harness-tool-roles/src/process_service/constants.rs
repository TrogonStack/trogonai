//! Environment policy for role-run processes.

/// Variables a child may inherit from the host. Everything else, credentials
/// included, stays behind.
pub const INHERITED_VARIABLES: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TERM", "SHELL",
];

pub(crate) const FALLBACK_PATH: &str = "/usr/bin:/bin";
