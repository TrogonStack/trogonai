//! The launcher's own configuration: what to run, and where its artifacts are.

use serde::{Deserialize, Serialize};

/// A launcher configuration is not one [`validate_launcher_config`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a valid tmux launcher configuration")]
pub struct InvalidTmuxLauncherConfigError;

/// The name [`InvalidTmuxLauncherConfigError`] had before every error type ended in `Error`.
pub type InvalidTmuxLauncherConfig = InvalidTmuxLauncherConfigError;

/// Everything the launcher process needs to start a shell under tmux.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherConfig {
    /// The command that starts tmux itself.
    pub argv: Vec<String>,
    /// The working directory tmux is started in.
    pub cwd: String,
    /// The path the marker protocol's control socket is authenticated at.
    pub control_path: String,
    /// The nonce a launched shell must present over the control socket.
    pub control_nonce: String,
    /// Where the shell's bootstrap script is written.
    pub bootstrap_path: String,
    /// The bootstrap script's contents.
    pub bootstrap: String,
    /// Where a queued command's text is written, if there is one.
    pub command_path: Option<String>,
    /// The queued command's text, if there is one.
    pub command: Option<String>,
    /// A description of the interactive shell to start, if there is no
    /// queued command.
    pub interactive_source: Option<String>,
    /// The tmux control socket path.
    pub tmux_socket: String,
    /// The tmux target (session and pane) to attach to.
    pub tmux_target: String,
    /// Where the launcher appends lifecycle frames.
    pub lifecycle_path: String,
    /// Where the launcher writes the shell's identity.
    pub shell_identity_path: String,
    /// A marker file whose existence means the manifest is safe to read.
    pub manifest_ready_path: String,
    /// A marker file whose existence releases the launcher to start the
    /// shell.
    pub release_path: String,
    /// A marker file whose existence releases the launcher to run a command.
    pub command_release_path: String,
}

/// Whether `text` is an absolute POSIX path.
///
/// This crate does not target Windows, so `validateLauncherConfig`'s check
/// reduces to a leading `/`.
fn is_absolute(text: &str) -> bool {
    text.starts_with('/')
}

/// Every rule `validateLauncherConfig` applies to a launcher configuration
/// before it is trusted enough to start a shell with.
pub(crate) fn validate_launcher_config(config: &LauncherConfig) -> Result<(), InvalidTmuxLauncherConfigError> {
    let structurally_sound = !config.argv.is_empty()
        && is_absolute(&config.cwd)
        && is_absolute(&config.control_path)
        && is_absolute(&config.bootstrap_path)
        && is_absolute(&config.lifecycle_path)
        && is_absolute(&config.shell_identity_path)
        && is_absolute(&config.manifest_ready_path)
        && is_absolute(&config.release_path)
        && is_absolute(&config.command_release_path)
        && is_absolute(&config.tmux_socket)
        && !config.tmux_target.is_empty()
        && config.control_nonce.len() == super::CONTROL_NONCE_LEN
        && config.command.is_none() == config.command_path.is_none()
        && config.command.is_none() == config.interactive_source.is_some();
    if !structurally_sound {
        return Err(InvalidTmuxLauncherConfigError);
    }
    if let Some(command_path) = &config.command_path
        && !is_absolute(command_path)
    {
        return Err(InvalidTmuxLauncherConfigError);
    }
    Ok(())
}

/// Wraps `value` in single quotes for a POSIX shell, escaping any single
/// quote it contains.
pub(crate) fn quote_shell_word(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

/// Whether `args` (including the program name at index 0) invoke the
/// launcher: `<program> launcher <backend-identity>`.
pub fn is_launcher_mode(args: &[String]) -> bool {
    args.len() == 3 && args[1] == super::LAUNCHER_MODE
}

/// Whether `args` (including the program name at index 0) invoke a screen
/// capture: `<program> capture <backend-identity> <request>`.
pub fn is_capture_mode(args: &[String]) -> bool {
    args.len() == 4 && args[1] == super::CAPTURE_MODE
}

#[cfg(test)]
mod tests;
