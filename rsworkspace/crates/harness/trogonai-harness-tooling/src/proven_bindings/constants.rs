//! Words that tell where a command would run git.

/// Shell builtins that move the directory for the words after them.
pub(super) const DIRECTORY_CHANGES: &[&str] = &["cd", "pushd"];

/// Operators and builtins after which a directory change may no longer hold,
/// or may not have happened when the next command runs.
pub(super) const SCOPE_ENDS: &[&str] = &["|", "||", "&", ";", "popd"];

/// Characters that open or close a subshell or a group, whose directory
/// changes end with it.
pub(super) const SCOPE_BRACKETS: &str = "(){}";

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

/// Words that run the word after them as a command: whatever follows one is
/// still in the place a command's name goes.
pub(super) const COMMAND_PREFIXES: &[&str] = &[
    "!", "builtin", "command", "env", "eval", "exec", "nice", "nohup", "sudo", "time", "xargs",
];

/// Reserved words after which the next word is still a command's name.
pub(super) const SHELL_KEYWORDS: &[&str] = &["if", "then", "elif", "else", "while", "until", "do"];

/// Shells that run the word after `-c` as a script.
pub(super) const SCRIPT_SHELLS: &[&str] = &["sh", "bash", "dash", "ksh", "zsh"];
