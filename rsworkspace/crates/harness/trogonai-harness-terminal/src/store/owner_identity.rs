//! Which runtime process instance owns a terminal record, and whether that
//! process still runs.
//!
//! `Record::host_identity` is written by the process that owns the record.
//! Only an owner proven gone permits another process to change the record:
//! plain text naming a host, or a pid on its own, proves nothing, because a
//! pid is reused and text is copied.

use std::fmt;
use std::str::FromStr;

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

use crate::shell::Backend;

use super::record::Record;

use crate::store::constants::{INSTANCE_BYTES, OWNER_IDENTITY_PREFIX};

/// The random identity one the runtime process instance picks for itself at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OwnerInstanceId([u8; INSTANCE_BYTES]);

impl OwnerInstanceId {
    /// The instance identified by `bytes`.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; INSTANCE_BYTES]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for OwnerInstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Why text is not an [`OwnerInstanceId`] or an [`OwnerIdentity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an trogonai process owner identity")]
pub struct InvalidOwnerIdentityError;

/// The name [`InvalidOwnerIdentityError`] had before every error type ended in `Error`.
pub type InvalidOwnerIdentity = InvalidOwnerIdentityError;

impl FromStr for OwnerInstanceId {
    type Err = InvalidOwnerIdentityError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if text.len() != INSTANCE_BYTES * 2
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(InvalidOwnerIdentityError);
        }
        // The check above already refused uppercase, which the shared decoder
        // would accept: an instance id has one spelling.
        trogonai_harness_types::hex::decode_array::<INSTANCE_BYTES>(text)
            .map(Self)
            .ok_or(InvalidOwnerIdentityError)
    }
}

/// One running runtime process instance, bound to the operating-system process
/// it runs as: `trogonai-process-v1/<instance>/<pid>/<process token>`.
///
/// The process token is what makes the pid evidence: it names the one start
/// of that pid, so a reused pid never matches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OwnerIdentity {
    instance: OwnerInstanceId,
    pid: ProcessId,
    token: ProcessInstanceToken,
}

impl OwnerIdentity {
    /// The instance `instance`, running as `pid` whose start is `token`.
    #[must_use]
    pub const fn new(instance: OwnerInstanceId, pid: ProcessId, token: ProcessInstanceToken) -> Self {
        Self { instance, pid, token }
    }

    /// The instance's own random identity.
    #[must_use]
    pub const fn instance(&self) -> OwnerInstanceId {
        self.instance
    }

    /// The process the instance runs as.
    #[must_use]
    pub const fn pid(&self) -> ProcessId {
        self.pid
    }

    /// The start of [`Self::pid`] the instance runs as.
    #[must_use]
    pub const fn token(&self) -> &ProcessInstanceToken {
        &self.token
    }

    fn liveness(&self, processes: &dyn BackgroundProcesses) -> OwnerLiveness {
        OwnerLiveness::from(processes.match_token(&self.pid.to_string(), &self.token))
    }
}

impl fmt::Display for OwnerIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{OWNER_IDENTITY_PREFIX}/{}/{}/{}",
            self.instance, self.pid, self.token
        )
    }
}

impl FromStr for OwnerIdentity {
    type Err = InvalidOwnerIdentityError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.splitn(4, '/');
        if parts.next() != Some(OWNER_IDENTITY_PREFIX) {
            return Err(InvalidOwnerIdentityError);
        }
        let instance = parts.next().ok_or(InvalidOwnerIdentityError)?.parse()?;
        let pid_text = parts.next().ok_or(InvalidOwnerIdentityError)?;
        if pid_text.is_empty() || !pid_text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(InvalidOwnerIdentityError);
        }
        let pid = pid_text
            .parse::<i32>()
            .ok()
            .and_then(ProcessId::new)
            .ok_or(InvalidOwnerIdentityError)?;
        let token = parts
            .next()
            .ok_or(InvalidOwnerIdentityError)?
            .parse()
            .map_err(|_| InvalidOwnerIdentityError)?;
        Ok(Self::new(instance, pid, token))
    }
}

/// Whether the owner of a record still runs. Only [`Self::Gone`] permits
/// another process to change the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerLiveness {
    Running,
    Gone,
    Unknown,
}

impl From<TokenMatch> for OwnerLiveness {
    fn from(evidence: TokenMatch) -> Self {
        match evidence {
            TokenMatch::Matched => Self::Running,
            TokenMatch::Missing | TokenMatch::Mismatched => Self::Gone,
            TokenMatch::Unavailable => Self::Unknown,
        }
    }
}

/// Who a record says owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordOwner {
    /// A runtime process instance, checkable through its process token.
    Instance(OwnerIdentity),
    /// A record written before owners were bound to a process instance.
    /// Its owner can only be judged through its own terminal.
    Legacy,
}

impl RecordOwner {
    fn of(record: &Record) -> Self {
        record.host_identity.parse().map_or(Self::Legacy, Self::Instance)
    }
}

/// The runtime process instance doing the reconciling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReconcilingOwner(OwnerIdentity);

impl ReconcilingOwner {
    pub(crate) const fn new(identity: OwnerIdentity) -> Self {
        Self(identity)
    }

    /// Whether `record`'s owner still runs, as far as `processes` can tell.
    ///
    /// A record owned by this very instance is [`OwnerLiveness::Running`].
    /// A legacy native record is judged by its terminal process, which ends
    /// with the host that started it; one with no authenticated process
    /// proves nothing and is [`OwnerLiveness::Unknown`]. A legacy tmux record
    /// outlives its host by design, so its terminal says nothing about the
    /// host: it is [`OwnerLiveness::Gone`] here and tmux's own ownership
    /// manifest decides whether it is adopted.
    pub(crate) fn liveness_of(&self, record: &Record, processes: &dyn BackgroundProcesses) -> OwnerLiveness {
        match RecordOwner::of(record) {
            RecordOwner::Instance(owner) if owner == self.0 => OwnerLiveness::Running,
            RecordOwner::Instance(owner) => owner.liveness(processes),
            RecordOwner::Legacy if record.backend == Backend::Tmux => OwnerLiveness::Gone,
            RecordOwner::Legacy => legacy_terminal_liveness(record, processes),
        }
    }
}

fn legacy_terminal_liveness(record: &Record, processes: &dyn BackgroundProcesses) -> OwnerLiveness {
    let (Some(pid), Some(token)) = (record.pid.as_deref(), record.process_token.as_deref()) else {
        return OwnerLiveness::Unknown;
    };
    let Ok(token) = token.parse::<ProcessInstanceToken>() else {
        return OwnerLiveness::Unknown;
    };
    OwnerLiveness::from(processes.match_token(pid, &token))
}

#[cfg(test)]
mod tests;
