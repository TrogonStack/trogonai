//! How a captured command starts up, and the string a grant remembers it by.
//!
//! A shell command is approved once and may be replayed later, so what a grant
//! is keyed by has to name everything that decides what the command will
//! actually do. Running `npm test` under the user's login shell and running it
//! under a stripped environment are two different acts, and a key that spelled
//! them the same way would let the second one inherit an approval given for the
//! first. That is why an explicitly profiled command is remembered under an
//! encoded identity rather than under its own text.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use trogonai_harness_types::command_tool::CommandTool;

mod constants;
use constants::{IDENTITY_PREFIX, TTY_IDENTITY_PREFIX};

/// Which environment an explicitly profiled shell starts in.
///
/// Reaches the runtime as a string on the tool call, so the two names are part of the tool's input
/// contract rather than an internal spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellProfile {
    /// A stripped environment, holding only what the command was given.
    Clean,
    /// The user's own login environment.
    User,
}

impl ShellProfile {
    /// The name this profile is written as, on the wire and in an identity.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::User => "user",
        }
    }

    /// Reads a profile the model named, or nothing when the name is not one.
    ///
    /// Deliberately not lenient: an unrecognised profile is refused rather than defaulted,
    /// because defaulting picks an environment the caller did not ask for and then binds a
    /// grant to it.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "clean" => Some(Self::Clean),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

impl std::fmt::Display for ShellProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// What a captured command starts up inside.
///
/// Here they are one variant holding both, so the two cases cannot drift apart and every site
/// that reads the shell path reads the profile that selected it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CommandEnvironment {
    /// Whatever the process already had. Carries no shell path, because none
    /// was chosen, and therefore binds a grant to nothing but the command text.
    Legacy,
    /// A stripped environment rooted at the workspace, with no shell selected.
    WorkspaceClean,
    /// A named profile under a shell chosen when permission was granted.
    Shell {
        /// Which environment the shell starts in.
        profile: ShellProfile,
        /// The exact shell binary, part of the grant so execution cannot
        /// silently switch shells after approval.
        path: PathBuf,
    },
}

impl CommandEnvironment {
    /// An explicit profile under a named shell.
    #[must_use]
    pub fn shell(profile: ShellProfile, path: impl Into<PathBuf>) -> Self {
        Self::Shell {
            profile,
            path: path.into(),
        }
    }

    /// The shell this environment pins, when it pins one.
    #[must_use]
    pub fn shell_path(&self) -> Option<&Path> {
        match self {
            Self::Shell { path, .. } => Some(path),
            Self::Legacy | Self::WorkspaceClean => None,
        }
    }

    /// The name this environment is written as in a trace line.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::WorkspaceClean => "workspace_clean",
            Self::Shell { profile, .. } => profile.label(),
        }
    }

    /// Whether execution has to go through the selected shell.
    #[must_use]
    pub const fn requires_shell_route(&self) -> bool {
        matches!(self, Self::Shell { .. })
    }

    /// The string a stored grant for `command` is keyed by.
    ///
    /// A command with no chosen shell is its own identity, which is what keeps existing rules
    /// and grants written as plain command text working.
    #[must_use]
    pub fn permission_identity(&self, command: &str) -> CommandIdentity {
        match self {
            Self::Legacy | Self::WorkspaceClean => CommandIdentity(command.to_owned()),
            Self::Shell { profile, path } => {
                // The shell path is length-prefixed rather than delimited so a
                // `::` inside the path cannot be read as the separator before
                // the command. Splitting on the first `::` would let a shell at
                // `/opt/a::b/zsh` produce the same identity as a different shell
                // and a different command.
                let path = path.to_string_lossy();
                CommandIdentity(format!(
                    "{IDENTITY_PREFIX}{}:{}:{path}::{command}",
                    profile.label(),
                    path.len(),
                ))
            }
        }
    }

    /// The command as it is shown for approval, above a line naming the
    /// environment it will run in.
    ///
    /// The preamble is a shell comment, so what a person reads and what would run if they
    /// pasted it are the same text.
    #[must_use]
    pub fn approval_command(&self, command: &str) -> String {
        match self {
            Self::Legacy => format!("# shell.run profile=omitted (legacy)\n{command}"),
            Self::WorkspaceClean => {
                format!("# shell.run profile=clean workspace=root-fixed\n{command}")
            }
            Self::Shell { profile, path } => format!(
                "# shell.run profile={} shell={}\n{command}",
                profile.label(),
                path.display(),
            ),
        }
    }

    /// The permission identity for a TTY shell run.
    ///
    /// A TTY grant is distinct from the same command without a TTY, so the two cannot share a
    /// stored key.
    #[must_use]
    pub fn tty_permission_identity(&self, command: &str) -> CommandIdentity {
        CommandIdentity(format!(
            "{TTY_IDENTITY_PREFIX}{}",
            self.permission_identity(command).as_str()
        ))
    }
}

/// Which machine a tool's captured commands run on.
///
/// Distinct from [`CommandEnvironment`] because it is a property of the tool rather than of the
/// call: a browser workspace tool always runs where the workspace is, whatever profile a caller
/// asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturedCommandHost {
    /// The machine the runtime itself is running on.
    #[default]
    Native,
    /// A stripped environment fixed at the workspace root.
    WorkspaceClean,
}

/// The string a captured command's permission is stored under.
///
/// A separate type from the command because the two are not interchangeable and
/// the difference is invisible in a `String`: matching a rule against an
/// identity compares the command against an encoded shell path, and storing a
/// grant against a bare command binds it to every shell rather than to the one
/// that was approved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommandIdentity(String);

impl CommandIdentity {
    /// The identity as it is stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this identity encodes an explicitly chosen shell.
    #[must_use]
    pub fn is_explicit(&self) -> bool {
        is_explicit_permission_identity(&self.0)
    }

    /// The command alone, for matching a configured rule and for display.
    #[must_use]
    pub fn command(&self) -> &str {
        command_from_permission_identity(&self.0)
    }

    /// Gives up the wrapper.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl std::fmt::Display for CommandIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a stored command string carries an encoded environment.
#[must_use]
pub fn is_explicit_permission_identity(value: &str) -> bool {
    value.starts_with(IDENTITY_PREFIX) || value.starts_with(TTY_IDENTITY_PREFIX)
}

/// Strips the encoded environment, leaving the command a person would recognise.
///
/// Used for matching a configured permission rule and for showing a person what they are
/// approving, both of which are written in plain command text. A session grant keeps the
/// encoded form, because that is the half that pins the shell.
///
/// Returns the input unchanged whenever it is not an identity this module could
/// have written, including every string that merely starts with the prefix.
#[must_use]
pub fn command_from_permission_identity(identity: &str) -> &str {
    let environment_identity = identity.strip_prefix(TTY_IDENTITY_PREFIX).unwrap_or(identity);
    let Some(rest) = environment_identity.strip_prefix(IDENTITY_PREFIX) else {
        return environment_identity;
    };
    let Some((_profile, rest)) = rest.split_once(':') else {
        return identity;
    };
    let Some((declared_length, rest)) = rest.split_once(':') else {
        return identity;
    };
    let Ok(shell_length) = declared_length.parse::<usize>() else {
        return identity;
    };
    // `get` rather than an index: a length that disagrees with the path it
    // claims to measure can land mid-character, and that is a malformed identity
    // rather than a panic.
    let Some(tail) = rest.get(shell_length..) else {
        return identity;
    };
    tail.strip_prefix("::").unwrap_or(identity)
}

/// Whether a recorded tool call spent the authority to run a command.
///
/// [`Tool::uses_command_authority`] answers the same question for a call about to run, by
/// asking the registered tool. A record read back out of a session has no registry behind it,
/// and the tool it names may not exist any more, so this reads the name and the arguments as
/// they were written down. `run_command` is one of those names: it cannot be called today, and
/// a transcript that still holds one is shown the way it was shown then.
///
/// Arguments that are not readable JSON, or not an object, are not a command:
/// nothing in a malformed record says `exec` or a non-TTY `run`.
///
/// [`Tool::uses_command_authority`]: crate::tool::Tool::uses_command_authority
#[must_use]
pub fn is_captured_command_call(tool_name: &str, arguments_json: &str) -> bool {
    let legacy_terminal = match CommandTool::of(tool_name) {
        None => return false,
        Some(CommandTool::LegacyRunCommand) => return true,
        Some(CommandTool::LegacyTerminal) => true,
        Some(CommandTool::Shell | CommandTool::ShellSession) => false,
    };
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments_json) else {
        return false;
    };
    let Some(object) = arguments.as_object() else {
        return false;
    };
    let Some(action) = object.get("action").and_then(serde_json::Value::as_str) else {
        return false;
    };
    if legacy_terminal {
        return action == "exec";
    }
    if action != "run" {
        return false;
    }
    match object.get("tty") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Bool(tty)) => !tty,
        Some(_) => false,
    }
}

#[cfg(test)]
mod tests;
