/// Variables a server may inherit from this process. Everything else,
/// credentials included, stays behind; a server that needs more names it in
/// its own `env`.
pub(super) const INHERITED_VARIABLES: &[&str] = &[
    "PATH", "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "LC_CTYPE", "TMPDIR", "TERM", "SHELL",
];

/// The largest single write to a server's input. A full-document sync of a
/// large file fits; a guest that tries to push more at once is refused.
pub(super) const MAX_WRITE_BYTES: usize = 16 * 1024 * 1024;
