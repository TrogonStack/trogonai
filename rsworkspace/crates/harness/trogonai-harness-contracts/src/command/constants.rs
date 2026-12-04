/// The prefix marking a command string as an encoded environment identity.
///
/// Begins with `@`, which no shell command starts with by accident.
pub(super) const IDENTITY_PREFIX: &str = "@trogonai-terminal-env:";

/// The prefix marking a TTY shell-run identity.
///
/// Wrapped around an ordinary environment identity so a TTY grant cannot cover a non-TTY run.
pub(super) const TTY_IDENTITY_PREFIX: &str = "@trogonai-shell-mode:tty:";
