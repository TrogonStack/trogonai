//! Which shell a captured command starts in, and whether it may.
//!
//! Reading the login shell out of the password database stays with the host
//! that has one. What arrives here is the answer, which may be nothing.

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};

use crate::command_effect::TargetOs;

/// Why a login shell could not be settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoginShellError {
    /// The host named no login shell, so there is nothing to fall back from.
    #[error("no login shell is configured")]
    MissingLoginShell,
    /// The configured shell is a relative path, which names a different program
    /// depending on where a command happens to run.
    #[error("a login shell has to be named by an absolute path")]
    RelativeShellPath,
}

/// A shell the runtime knows how to start a command in.
///
/// The list is short because each entry needs its own reviewed argument vector, not because
/// other shells are unwelcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    /// `bash`.
    Bash,
    /// `zsh`.
    Zsh,
}

impl ShellKind {
    /// Which shell this path names, judged by its file name.
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        match path.file_name()?.to_str()? {
            "bash" => Some(Self::Bash),
            "zsh" => Some(Self::Zsh),
            _ => None,
        }
    }
}

/// The shell used when the configured one is not one the runtime can start.
#[must_use]
pub const fn fallback_login_shell(target_os: TargetOs) -> &'static str {
    match target_os {
        TargetOs::MacOs => "/bin/zsh",
        TargetOs::Linux | TargetOs::Other => "/bin/bash",
    }
}

/// The shell a captured command will actually start in.
///
/// An unsupported shell falls back rather than failing, because the person's shell choice is
/// not the runtime's to refuse; a missing or relative one fails, because there is nothing to fall back
/// *from* and guessing would bind a grant to a program nobody named.
///
/// # Errors
///
/// Returns [`LoginShellError`] when no shell is configured, or when the
/// configured one is not an absolute path.
pub fn supported_login_shell(configured: Option<&Path>, target_os: TargetOs) -> Result<PathBuf, LoginShellError> {
    let path = configured.ok_or(LoginShellError::MissingLoginShell)?;
    if !path.is_absolute() {
        return Err(LoginShellError::RelativeShellPath);
    }
    if ShellKind::of(path).is_some() {
        return Ok(path.to_path_buf());
    }
    Ok(PathBuf::from(fallback_login_shell(target_os)))
}

/// What a command asking for a profile starts up inside.
///
/// That check cannot fail: the only paths that reach it are absolute and of a supported kind,
/// because [`supported_login_shell`] already replaced anything else.
///
/// # Errors
///
/// Returns [`LoginShellError`] when no usable login shell can be settled.
pub fn shell_environment(
    configured: Option<&Path>,
    profile: Option<ShellProfile>,
    target_os: TargetOs,
) -> Result<CommandEnvironment, LoginShellError> {
    let selected = profile.unwrap_or(ShellProfile::User);
    let path = supported_login_shell(configured, target_os)?;
    Ok(CommandEnvironment::shell(selected, path))
}

/// The shell a native command host starts commands in, settled from host facts.
///
/// One value carries both the configured answer the permission fingerprint and
/// the shell tool bind to, and the executable the model is told about, so the
/// two cannot be derived from different sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandShell {
    configured: Option<PathBuf>,
    target_os: TargetOs,
}

impl CommandShell {
    /// The shell `configured` names on `target_os`, which may be nothing.
    #[must_use]
    pub const fn new(configured: Option<PathBuf>, target_os: TargetOs) -> Self {
        Self { configured, target_os }
    }

    /// The login shell the host recorded, before any fallback.
    #[must_use]
    pub fn configured(&self) -> Option<&Path> {
        self.configured.as_deref()
    }

    /// The platform the shell is resolved for.
    #[must_use]
    pub const fn target_os(&self) -> TargetOs {
        self.target_os
    }

    /// The program a user-profile command actually starts in, when one can be
    /// settled.
    #[must_use]
    pub fn executable(&self) -> Option<PathBuf> {
        supported_login_shell(self.configured(), self.target_os).ok()
    }
}

/// Where a command host learns its [`CommandShell`].
///
/// Asynchronous because the native answer comes from the password database,
/// which is asked lazily so commands that never run a shell never pay for it.
#[async_trait::async_trait]
pub trait CommandShellSource: Send + Sync {
    /// The shell this host settled on.
    async fn command_shell(&self) -> CommandShell;
}

#[async_trait::async_trait]
impl CommandShellSource for CommandShell {
    async fn command_shell(&self) -> CommandShell {
        self.clone()
    }
}

#[cfg(test)]
mod tests;
