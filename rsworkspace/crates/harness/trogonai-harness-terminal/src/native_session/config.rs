//! The native launcher's own configuration: what to run, and where its
//! control artifacts are.

use std::path::Path;

use serde::{Deserialize, Serialize};
use trogonai_harness_host::private_file::{PrivateFileError, PrivateFiles};

use crate::render::Dimensions;

/// A launcher configuration is not one [`validate_launcher_config`] accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a valid native launcher configuration")]
pub struct InvalidNativeLauncherConfigError;

/// The name [`InvalidNativeLauncherConfigError`] had before every error type ended in `Error`.
pub type InvalidNativeLauncherConfig = InvalidNativeLauncherConfigError;

/// Everything the native launcher process needs to start a shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherConfig {
    /// The command to start, `argv[0]` its executable.
    pub argv: Vec<String>,
    /// The absolute path the command starts in.
    pub cwd: String,
    /// The pty's starting size.
    pub dimensions: Dimensions,
    /// Where the marker handshake's control socket is bound.
    pub control_path: String,
    /// What every accepted marker frame must present to be accepted at all.
    pub control_nonce: String,
    /// Where the bootstrap script this launcher writes and the started
    /// shell reads once, then both delete, lives.
    pub bootstrap_path: String,
    /// The bootstrap script's own contents.
    pub bootstrap: String,
    /// Where a queued command's text lives, when one is queued: `None`
    /// exactly when [`Self::command`] is `None`.
    pub command_path: Option<String>,
    /// A command queued to run once the shell reports itself ready, when
    /// one is queued.
    pub command: Option<String>,
}

/// Whether `text` is an absolute POSIX path.
fn is_absolute(text: &str) -> bool {
    text.starts_with('/')
}

/// Whether the arguments invoke the native launcher subcommand with its expected argument
/// count.
pub fn is_launcher_mode(args: &[String]) -> bool {
    args.len() == 2 && args[1] == super::LAUNCHER_MODE
}

/// `args[0]` is the program name, `args[1]` selects the mode, and
/// `args[2]`/`args[3]`/`args[4]` are the control socket path, the nonce and
/// the event name [`run_control_marker`](super::run_control_marker::run_control_marker)
/// reads out of `args` once this predicate is satisfied.
pub fn is_control_mode(args: &[String]) -> bool {
    args.len() == 5 && args[1] == super::CONTROL_MODE
}

/// Every rule `runLauncher` applies to a launcher configuration right after
/// parsing it, before trusting it enough to start a shell with.
pub fn validate_launcher_config(config: &LauncherConfig) -> Result<(), InvalidNativeLauncherConfigError> {
    let structurally_sound = !config.argv.is_empty()
        && is_absolute(&config.cwd)
        && is_absolute(&config.control_path)
        && is_absolute(&config.bootstrap_path)
        && config.control_nonce.len() == super::CONTROL_NONCE_LEN
        && config.command.is_none() == config.command_path.is_none();
    if !structurally_sound {
        return Err(InvalidNativeLauncherConfigError);
    }
    if let Some(command_path) = &config.command_path
        && !is_absolute(command_path)
    {
        return Err(InvalidNativeLauncherConfigError);
    }
    Ok(())
}

/// Writes one file `runLauncher` refuses to overwrite: the bootstrap
/// script, or a queued command, each written once and read once.
///
/// # Errors
///
/// Returns [`PrivateFileError::Failed`] when `path` already exists, or when
/// the file could not be created, written or synced, and
/// [`PrivateFileError::Unsupported`] on a host with no notion of
/// owner-only files.
pub async fn write_private_launcher_file(
    files: &dyn PrivateFiles,
    path: &Path,
    bytes: &[u8],
) -> Result<(), PrivateFileError> {
    files.create_exclusive(path, bytes).await
}

#[cfg(test)]
mod tests;
