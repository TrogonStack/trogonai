//! The argument vector a captured command is actually started with.
//!
//! Nothing here starts anything. It answers what would be started.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};

use crate::command_effect::TargetOs;
use crate::login_shell::{ShellKind, supported_login_shell};

mod constants;
use constants::CAPTURED_ZSH_USER_PRELUDE;
pub use constants::MAX_SHELL_PATH_BYTES;
pub(crate) use constants::ZSH_COMMAND_PRELUDE;

/// Why a named shell is not one that can be asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a shell has to be named by non-empty text of at most {MAX_SHELL_PATH_BYTES} bytes")]
pub struct InvalidShellError;
/// Former name of [`InvalidShellError`].
pub type InvalidShell = InvalidShellError;

/// Why a shell invocation could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvocationError {
    /// The host named no login shell, so there is nothing to fall back from.
    #[error("no login shell is configured")]
    MissingLoginShell,
    /// The shell is a relative path, which names a different program depending
    /// on where a command happens to run.
    #[error("a shell has to be named by an absolute path")]
    RelativeShellPath,
    /// The shell is one the runtime has no reviewed argument vector for.
    #[error("that shell is not one trogonai knows how to start a command in")]
    UnsupportedShell,
}

impl From<crate::login_shell::LoginShellError> for InvocationError {
    fn from(error: crate::login_shell::LoginShellError) -> Self {
        match error {
            crate::login_shell::LoginShellError::MissingLoginShell => Self::MissingLoginShell,
            crate::login_shell::LoginShellError::RelativeShellPath => Self::RelativeShellPath,
        }
    }
}

/// Which shell a caller is asking for.
///
/// Naming the person's login shell and naming a path are kept apart rather than collapsed into
/// a path, because the first is a request to be resolved at the moment of the run and the
/// second is a decision already made. A grant recorded against the first still applies after
/// the person changes their shell; a grant recorded against the second does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellSpec {
    /// Whatever the host says this person's login shell is.
    UserLogin,
    /// This program, started this way.
    Executable {
        /// Where the shell is.
        path: PathBuf,
        /// Whether to skip the person's startup files.
        clean_start: bool,
    },
}

impl ShellSpec {
    /// Names a shell by path, refusing text that is not a path at all.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidShellError`] for empty text, text past
    /// [`MAX_SHELL_PATH_BYTES`], or text carrying a NUL, which no host can open.
    pub fn executable(path: impl AsRef<Path>, clean_start: bool) -> Result<Self, InvalidShellError> {
        let path = path.as_ref();
        let bytes = path.as_os_str().as_encoded_bytes();
        if bytes.is_empty() || bytes.len() > MAX_SHELL_PATH_BYTES || bytes.contains(&0) {
            return Err(InvalidShellError);
        }
        Ok(Self::Executable {
            path: path.to_path_buf(),
            clean_start,
        })
    }
}

/// A shell and the words it is started with.
///
/// The first word is the shell itself, the way an argument vector is handed to a
/// process, so [`Invocation::argv`] can be passed on unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    path: PathBuf,
    argv: Vec<String>,
}

impl Invocation {
    /// Where the shell is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The words the shell is started with, including its own name.
    #[must_use]
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    /// Adds the command the shell is to run.
    ///
    /// Last, because everything after `-c` is the command's, not the shell's.
    pub fn set_command(&mut self, command: &str) {
        self.argv.push("-c".to_owned());
        self.argv.push(command.to_owned());
    }

    /// Drops the trailing `-i`.
    ///
    /// A shell running one command and exiting has no terminal to be interactive
    /// with, and `bash -i` reading its interactive startup files would let those
    /// files change what the approved command does.
    fn without_interactive(mut self) -> Self {
        debug_assert_eq!(self.argv.last().map(String::as_str), Some("-i"));
        self.argv.pop();
        self
    }

    /// The invocation written the way a person would type it.
    ///
    /// Every word is quoted, including the ones that need no quoting. This is
    /// shown to a person deciding whether to approve, so a word that looks
    /// harmless unquoted and means something else to a shell is not a way to
    /// mislead them.
    #[must_use]
    pub fn command_line(&self) -> String {
        self.argv
            .iter()
            .map(|word| shell_word(word))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// One word, quoted so a shell reads it back as exactly itself.
///
/// Single quotes take everything literally, so the only thing that needs saying
/// is the single quote itself: leave the quoting, say one, start again.
#[must_use]
pub fn shell_word(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for character in word.chars() {
        match character {
            '\'' => quoted.push_str("'\"'\"'"),
            other => quoted.push(other),
        }
    }
    quoted.push('\'');
    quoted
}

/// The argument vector that starting the asked-for shell would mean.
///
/// # Errors
///
/// Returns [`InvocationError`] when no login shell can be settled, when the
/// shell is named by a relative path, or when it is not one the runtime starts commands
/// in.
pub fn resolve(
    configured_login_shell: Option<&Path>,
    spec: &ShellSpec,
    target_os: TargetOs,
) -> Result<Invocation, InvocationError> {
    let (path, clean_start) = match spec {
        ShellSpec::UserLogin => (supported_login_shell(configured_login_shell, target_os)?, false),
        ShellSpec::Executable { path, clean_start } => (path.clone(), *clean_start),
    };
    if !path.is_absolute() {
        return Err(InvocationError::RelativeShellPath);
    }
    let kind = ShellKind::of(&path).ok_or(InvocationError::UnsupportedShell)?;

    let mut argv = vec![path.to_string_lossy().into_owned()];
    match (kind, clean_start) {
        (ShellKind::Bash, true) => {
            argv.push("--noprofile".to_owned());
            argv.push("--norc".to_owned());
        }
        (ShellKind::Bash, false) => argv.push("--login".to_owned()),
        (ShellKind::Zsh, true) => argv.push("-f".to_owned()),
        (ShellKind::Zsh, false) => argv.push("-l".to_owned()),
    }
    argv.push("-i".to_owned());
    Ok(Invocation { path, argv })
}

/// Which shell a profile amounts to for this person.
///
/// A person asking for their own environment gets [`ShellSpec::UserLogin`] back
/// whenever their configured shell is one the runtime can start, so the answer keeps
/// meaning "their shell" rather than freezing today's path. It becomes a named
/// path only when the runtime had to substitute one, because then the answer is the runtime's
/// choice and saying whose shell it is would be wrong.
///
/// # Errors
///
/// Returns [`InvocationError`] when no usable login shell can be settled.
pub fn profile_shell(
    configured_login_shell: Option<&Path>,
    profile: ShellProfile,
    target_os: TargetOs,
) -> Result<ShellSpec, InvocationError> {
    match profile {
        ShellProfile::Clean => {
            let path = supported_login_shell(configured_login_shell, target_os)?;
            let spec = ShellSpec::Executable {
                path,
                clean_start: true,
            };
            resolve(None, &spec, target_os)?;
            Ok(spec)
        }
        ShellProfile::User => {
            let Some(configured) = configured_login_shell else {
                return Ok(ShellSpec::UserLogin);
            };
            let path = supported_login_shell(Some(configured), target_os)?;
            if path == configured {
                return Ok(ShellSpec::UserLogin);
            }
            Ok(ShellSpec::Executable {
                path,
                clean_start: false,
            })
        }
    }
}

/// What starting `spec` means, as the environment a grant is recorded
/// against.
///
/// The companion of [`crate::login_shell::shell_environment`], for a caller that has been
/// handed a shell rather than a profile: an explicitly named shell started clean is the clean
/// environment, and everything else, the person's login shell included, is their own.
///
/// # Errors
///
/// Returns [`InvocationError`] as [`resolve`] does. Unlike
/// [`crate::login_shell::shell_environment`], whose shell is always one the runtime
/// settled itself, the spec here comes from a caller, so a relative or
/// unsupported shell is reachable and is refused rather than approved.
pub fn shell_environment_for_spec(
    configured_login_shell: Option<&Path>,
    spec: &ShellSpec,
    target_os: TargetOs,
) -> Result<CommandEnvironment, InvocationError> {
    let invocation = resolve(configured_login_shell, spec, target_os)?;
    let profile = match spec {
        ShellSpec::UserLogin | ShellSpec::Executable { clean_start: false, .. } => ShellProfile::User,
        ShellSpec::Executable { clean_start: true, .. } => ShellProfile::Clean,
    };
    Ok(CommandEnvironment::shell(profile, invocation.path()))
}

enum StreamMode {
    Captured,
    Terminal,
}

/// The argument vector one captured command is started with.
///
/// # Errors
///
/// Returns [`InvocationError::UnsupportedShell`] for an environment that is not
/// a shell at all, and the rest as [`resolve`] does.
pub fn captured_invocation(
    environment: &CommandEnvironment,
    command: &str,
    target_os: TargetOs,
) -> Result<Invocation, InvocationError> {
    command_invocation(environment, command, target_os, StreamMode::Captured)
}

/// The argument vector one command with a terminal is started with.
///
/// # Errors
///
/// Returns [`InvocationError`] when the environment cannot start a shell.
pub fn terminal_command_invocation(
    environment: &CommandEnvironment,
    command: &str,
    target_os: TargetOs,
) -> Result<Invocation, InvocationError> {
    command_invocation(environment, command, target_os, StreamMode::Terminal)
}

fn command_invocation(
    environment: &CommandEnvironment,
    command: &str,
    target_os: TargetOs,
    streams: StreamMode,
) -> Result<Invocation, InvocationError> {
    let CommandEnvironment::Shell { profile, path } = environment else {
        return Err(InvocationError::UnsupportedShell);
    };
    let (mut invocation, command) = match profile {
        ShellProfile::Clean => {
            let spec = ShellSpec::Executable {
                path: path.clone(),
                clean_start: true,
            };
            let command = match ShellKind::of(path) {
                Some(ShellKind::Zsh) => Cow::Owned(format!("{ZSH_COMMAND_PRELUDE}{command}")),
                _ => Cow::Borrowed(command),
            };
            (resolve(None, &spec, target_os)?.without_interactive(), command)
        }
        ShellProfile::User => {
            let invocation = resolve(Some(path), &ShellSpec::UserLogin, target_os)?;
            match ShellKind::of(path) {
                // Bash reads no aliases for a non-interactive shell, and a
                // person's aliases are part of what their own environment means
                // to them.
                Some(ShellKind::Bash) => {
                    let mut invocation = invocation.without_interactive();
                    invocation.argv.push("-O".to_owned());
                    invocation.argv.push("expand_aliases".to_owned());
                    (invocation, Cow::Borrowed(command))
                }
                Some(ShellKind::Zsh) => {
                    let mut invocation = invocation;
                    if matches!(streams, StreamMode::Captured) {
                        invocation.argv.push("+m".to_owned());
                    }
                    (
                        invocation,
                        Cow::Owned(format!("{CAPTURED_ZSH_USER_PRELUDE}{ZSH_COMMAND_PRELUDE}{command}")),
                    )
                }
                _ => (invocation, Cow::Borrowed(command)),
            }
        }
    };
    invocation.set_command(&command);
    Ok(invocation)
}

#[cfg(test)]
mod tests;
