//! What a tmux backend records about the pane and shell it owns.

use serde::{Deserialize, Serialize};
use trogonai_harness_types::ProcessInstanceToken;

fn default_manifest_schema_version() -> u16 {
    1
}

/// The manifest a tmux backend writes to disk: what pane and shell it owns.
///
/// Field order, including where `schema_version` falls, matches the
/// reference: this type's JSON text is a durable file format read back after
/// a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManifestWire {
    /// The manifest format version; absent on read defaults to `1`.
    #[serde(default = "default_manifest_schema_version")]
    pub schema_version: u16,
    /// The backend identity this manifest belongs to.
    pub backend_identity: String,
    /// The tmux session name this backend owns.
    pub session_name: String,
    /// The tmux pane id this backend owns.
    pub pane_id: String,
    /// The pid tmux reports for the pane's foreground process, as recorded
    /// when the manifest was written.
    pub pane_pid: String,
    /// The process instance token recorded for that pid.
    pub pane_process_token: String,
}

/// A [`ManifestWire`] read back from disk is not one `loadManifest` will
/// trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a tmux manifest")]
pub struct MalformedTmuxManifestError;

impl ManifestWire {
    /// The pure validation `loadManifest` applies once it has parsed a
    /// manifest's JSON text: the schema version must be the one this backend
    /// writes, and the backend identity must be well-formed.
    pub(crate) fn validated(self) -> Result<Self, MalformedTmuxManifestError> {
        if self.schema_version != 1 || !super::valid_backend_identity(&self.backend_identity) {
            return Err(MalformedTmuxManifestError);
        }
        Ok(self)
    }
}

/// A process identity recovered live from the operating system, rather than
/// read back from a manifest written earlier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedProcessIdentity {
    /// The pid, as text.
    pub pid: String,
    /// The process instance token for that pid.
    pub process_token: String,
}

/// Where the identity the runtime checks a pane's owning process against comes from.
pub(crate) enum OwnerEvidence {
    /// A manifest written earlier and read back from disk.
    Manifest(ManifestWire),
    /// A process identity captured live from the operating system.
    ProcessIdentity(AuthenticatedProcessIdentity),
}

impl OwnerEvidence {
    /// The pid and process token this evidence asserts, regardless of which
    /// source it came from.
    pub(crate) fn process_identity(self) -> AuthenticatedProcessIdentity {
        match self {
            Self::Manifest(manifest) => AuthenticatedProcessIdentity {
                pid: manifest.pane_pid,
                process_token: manifest.pane_process_token,
            },
            Self::ProcessIdentity(identity) => identity,
        }
    }
}

/// The wire shape `writeShellIdentity` writes and `loadShellIdentity` reads:
/// a raw pid and an unvalidated process token string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShellIdentityWire {
    /// The shell's pid.
    pub pid: u32,
    /// The shell's process instance token, as text.
    pub process_token: String,
}

/// A shell identity is not one [`ShellIdentityWire`]'s fields can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("that is not a tmux shell identity")]
pub struct MalformedTmuxShellIdentityError;

/// A launched shell's identity, validated: a positive pid and a well-formed
/// process instance token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellIdentity {
    /// The shell's pid.
    pub pid: i32,
    /// The shell's process instance token.
    pub process_token: ProcessInstanceToken,
}

impl TryFrom<ShellIdentityWire> for ShellIdentity {
    type Error = MalformedTmuxShellIdentityError;

    /// The pure validation `loadShellIdentity` applies once it has read a
    /// [`ShellIdentityWire`] from disk: the pid must fit a POSIX `pid_t` and
    /// be positive, and the process token must parse.
    fn try_from(wire: ShellIdentityWire) -> Result<Self, Self::Error> {
        let pid = i32::try_from(wire.pid).map_err(|_| MalformedTmuxShellIdentityError)?;
        if pid <= 0 {
            return Err(MalformedTmuxShellIdentityError);
        }
        let process_token = wire
            .process_token
            .parse()
            .map_err(|_: trogonai_harness_types::ProcessInstanceTokenError| MalformedTmuxShellIdentityError)?;
        Ok(Self { pid, process_token })
    }
}

#[cfg(test)]
mod tests;
