use std::path::PathBuf;

/// The host's `python3`, only from a directory every lease mounts. `PATH` can
/// name one under a home directory, which a lease cannot see.
pub fn guest_visible_python() -> Option<PathBuf> {
    which::which_in("python3", Some("/usr/bin:/bin"), "/").ok()
}

/// An absolute path for a binary Cargo or Bazel names. Bazel hands tests a
/// path relative to the runfiles root, which a child started from another
/// directory cannot resolve.
#[allow(dead_code)]
pub fn absolute(path: &str) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|error| panic!("resolving {path}: {error}"))
}
