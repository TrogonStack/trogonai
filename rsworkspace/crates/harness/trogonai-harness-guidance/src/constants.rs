/// Directories never walked into, and under which a missing path is a build
/// output rather than a stale reference, whatever `.gitignore` says.
pub(crate) const ALWAYS_IGNORED: [&str; 9] = [
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "coverage",
    ".next",
    ".turbo",
];

/// Where mise looks for its config, relative to the workspace root.
pub(crate) const MISE_CONFIGS: [&str; 7] = [
    "mise.toml",
    ".mise.toml",
    "mise.local.toml",
    "mise/config.toml",
    ".mise/config.toml",
    ".config/mise.toml",
    ".config/mise/config.toml",
];

/// Where mise looks for file tasks, relative to the workspace root.
pub(crate) const MISE_TASK_DIRS: [&str; 5] = [
    "mise-tasks",
    ".mise-tasks",
    "mise/tasks",
    ".mise/tasks",
    ".config/mise/tasks",
];

pub(crate) const NEGATIONS: [&str; 7] = ["never", "not", "don't", "dont", "avoid", "no", "without"];

pub(crate) const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";
