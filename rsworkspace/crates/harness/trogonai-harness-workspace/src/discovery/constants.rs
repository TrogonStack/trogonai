/// How many candidates a discovery collects before it stops looking.
pub const DEFAULT_CANDIDATE_CAP: usize = 100_000;

/// The longest workspace-relative path a discovery keeps.
pub const MAX_RELATIVE_PATH_BYTES: usize = 2048;

/// How many entries, files and folders together, a walk collects per file the
/// cap allows. Below it the cap keeps a sorted prefix; past it the walk stops
/// entering folders, so a tree of empty folders cannot exhaust memory.
pub(super) const COLLECT_FACTOR: usize = 4;

/// Absolute paths a trusted Git is looked for at.
#[cfg(not(windows))]
pub const TRUSTED_GIT_PROGRAMS: &[&str] = &[
    "/usr/bin/git",
    "/bin/git",
    "/usr/local/bin/git",
    "/opt/homebrew/bin/git",
    "/opt/local/bin/git",
    "/run/current-system/sw/bin/git",
];

/// Absolute paths a trusted Git is looked for at.
#[cfg(windows)]
pub const TRUSTED_GIT_PROGRAMS: &[&str] = &[
    "C:\\Program Files\\Git\\cmd\\git.exe",
    "C:\\Program Files\\Git\\bin\\git.exe",
];
