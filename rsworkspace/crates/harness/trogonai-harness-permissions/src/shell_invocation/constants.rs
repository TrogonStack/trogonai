/// How long a shell path may be.
///
/// It is the host's own limit rather than a judgement about shells: a path this long is not a
/// shell somebody configured.
pub const MAX_SHELL_PATH_BYTES: usize = 4096;

/// The prelude a captured command running in the person's own zsh is prefixed
/// with.
///
/// An interactive zsh, and the startup files it reads first, may leave a TERM trap installed; a
/// command that then kills itself with TERM would be reported as having exited with whatever
/// the trap returned rather than as having been signalled. Clearing the trap leaves the command
/// in charge of what its own termination means. `builtin` is escaped so that an alias or
/// function of that name cannot stand in for it.
pub(super) const CAPTURED_ZSH_USER_PRELUDE: &str = "\\builtin trap - TERM; ";

/// The prelude every command started in zsh is prefixed with.
///
/// zsh's `equals` option expands an unquoted word that starts with `=`, such as a `======`
/// separator or the `==` in `[ a == b ]`, to the path of the command it names, and a word that
/// names no command aborts the rest of the command line. Commands are written for POSIX shells,
/// so zsh turns the option off right before the command, after startup files or a snapshot
/// replay have run.
pub(crate) const ZSH_COMMAND_PRELUDE: &str = "\\builtin unsetopt equals; ";
