//! Words that tell where a command would run git.

/// Shell builtins that move the directory for the words after them.
pub(super) const DIRECTORY_CHANGES: &[&str] = &["cd", "pushd"];

/// Variables and options that point git at a repository other than the one
/// it starts in. The command names it only by text this does not resolve.
pub(super) const GIT_LOCATION_SETTINGS: &[&str] = &[
    "GIT_DIR=",
    "GIT_WORK_TREE=",
    "GIT_COMMON_DIR=",
    "GIT_CONFIG",
    "--git-dir",
    "--work-tree",
];

/// Git's global options that take the next word as their value.
pub(super) const GIT_OPTIONS_WITH_VALUE: &[&str] =
    &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"];

/// How many scripts inside scripts are followed before the answer is only
/// "somewhere".
pub(super) const MAX_NESTED_SCRIPTS: usize = 3;

/// Characters a shell splits words at, besides white space.
pub(super) const SHELL_WORD_BREAKS: &str = ";&|()<>'\"`";
