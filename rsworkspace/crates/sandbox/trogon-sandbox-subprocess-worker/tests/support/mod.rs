use std::path::PathBuf;

/// The host's `python3`, only from a directory every lease mounts. `PATH` can
/// name one under a home directory, which a lease cannot see.
pub fn guest_visible_python() -> Option<PathBuf> {
    which::which_in("python3", Some("/usr/bin:/bin"), "/").ok()
}
