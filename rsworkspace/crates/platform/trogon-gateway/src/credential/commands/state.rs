use std::ops::Deref;

use trogon_credential_aggregate::CredentialEvolveError;
use trogon_credential_aggregate::proto::{
    decode_active_state, decode_cleanup_failed_state, decode_destroy_requested_state, decode_destroyed_state,
    decode_message_field, decode_pending_write_state, decode_revoked_state, decode_write_failed_state,
};
use trogon_credential_domain::{
    CredentialId, CredentialIdentity, CredentialKey, CredentialMetadata, CredentialRef, CredentialStatus,
    CredentialVersion,
};
use trogon_decider_runtime::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_gateway_proto::credentials::{CredentialStateSnapshotCase, state_v1, v1};

#[derive(Clone, Debug, PartialEq)]
pub struct CredentialState {
    snapshot: state_v1::CredentialStateSnapshot,
    phase: CredentialPhase,
}

/// The identity or version available to commands at each lifecycle phase.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CredentialPhase {
    Missing,
    PendingWrite(CredentialIdentity),
    WriteFailed(CredentialIdentity),
    Active(CredentialRef),
    RotationPending(CredentialRef),
    Revoked(CredentialRef),
    DestroyRequested(CredentialRef),
    Destroyed(CredentialRef),
    CleanupFailed(CredentialRef),
}

impl CredentialState {
    pub(crate) fn phase(&self) -> &CredentialPhase {
        &self.phase
    }
}

impl Default for CredentialState {
    fn default() -> Self {
        Self {
            snapshot: trogon_credential_aggregate::initial_state(),
            phase: CredentialPhase::Missing,
        }
    }
}

impl Terminal for CredentialState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

impl Evolve<v1::CredentialEvent> for CredentialState {
    type Error = CredentialEvolveError;

    fn evolve(self, event: &v1::CredentialEvent) -> Result<Self, Self::Error> {
        Self::try_from(trogon_credential_aggregate::evolve(self.snapshot, event)?)
    }
}

impl StateSnapshot for CredentialState {
    type Payload = state_v1::CredentialStateSnapshot;
}

impl Deref for CredentialState {
    type Target = state_v1::CredentialStateSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.snapshot
    }
}

impl AsRef<state_v1::CredentialStateSnapshot> for CredentialState {
    fn as_ref(&self) -> &state_v1::CredentialStateSnapshot {
        &self.snapshot
    }
}

impl TryFrom<state_v1::CredentialStateSnapshot> for CredentialState {
    type Error = CredentialEvolveError;

    fn try_from(snapshot: state_v1::CredentialStateSnapshot) -> Result<Self, Self::Error> {
        let phase = match snapshot.state.as_ref().ok_or(CredentialEvolveError::MissingState)? {
            CredentialStateSnapshotCase::Missing(_) => CredentialPhase::Missing,
            CredentialStateSnapshotCase::PendingWrite(pending) => {
                CredentialPhase::PendingWrite(decode_pending_write_state(pending)?)
            }
            CredentialStateSnapshotCase::WriteFailed(failed) => {
                CredentialPhase::WriteFailed(decode_write_failed_state(failed)?.0)
            }
            CredentialStateSnapshotCase::Active(active) => CredentialPhase::Active(active_reference("active", active)?),
            CredentialStateSnapshotCase::RotationPending(pending) => {
                let active = decode_message_field("rotation_pending.active", &pending.active)?;
                CredentialPhase::RotationPending(active_reference("rotation_pending.active", active)?)
            }
            CredentialStateSnapshotCase::Revoked(revoked) => CredentialPhase::Revoked(decode_revoked_state(revoked)?),
            CredentialStateSnapshotCase::DestroyRequested(requested) => {
                CredentialPhase::DestroyRequested(decode_destroy_requested_state(requested)?.0)
            }
            CredentialStateSnapshotCase::Destroyed(destroyed) => {
                CredentialPhase::Destroyed(decode_destroyed_state(destroyed)?)
            }
            CredentialStateSnapshotCase::CleanupFailed(failed) => {
                CredentialPhase::CleanupFailed(decode_cleanup_failed_state(failed)?.0)
            }
        };
        Ok(Self { snapshot, phase })
    }
}

fn active_reference(
    field: &'static str,
    active: &state_v1::ActiveCredentialState,
) -> Result<CredentialRef, CredentialEvolveError> {
    let (metadata, previous) = decode_active_state(field, active)?;
    if !previous
        .iter()
        .chain([metadata.reference()])
        .is_sorted_by(|left, right| left.version() < right.version())
    {
        return Err(CredentialEvolveError::RotationVersionNotNewer);
    }
    Ok(metadata.reference().clone())
}

impl From<CredentialState> for state_v1::CredentialStateSnapshot {
    fn from(value: CredentialState) -> Self {
        value.snapshot
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CredentialDecideError {
    #[error("credential '{credential_id}' already exists")]
    AlreadyExists { credential_id: CredentialId },
    #[error("credential '{credential_id}' was revoked")]
    Revoked { credential_id: CredentialId },
    #[error("credential '{credential_id}' does not exist")]
    CredentialNotFound { credential_id: CredentialId },
    #[error("credential '{credential_id}' write is not pending")]
    CredentialWriteNotPending { credential_id: CredentialId },
    #[error("credential '{credential_id}' is not active")]
    CredentialNotActive { credential_id: CredentialId },
    #[error("credential '{credential_id}' rotation is already pending")]
    CredentialRotationAlreadyPending { credential_id: CredentialId },
    #[error("credential '{credential_id}' rotation is not pending")]
    CredentialRotationNotPending { credential_id: CredentialId },
    #[error("credential '{credential_id}' is not revoked or expired")]
    CredentialNotRevokedOrExpired { credential_id: CredentialId },
    #[error("credential '{credential_id}' destroy is already requested")]
    CredentialDestroyAlreadyRequested { credential_id: CredentialId },
    #[error("credential '{credential_id}' destroy is not pending")]
    CredentialDestroyNotPending { credential_id: CredentialId },
    #[error("credential '{credential_id}' was already destroyed")]
    CredentialAlreadyDestroyed { credential_id: CredentialId },
    #[error("credential '{key}' was recorded with another identity")]
    IdentityMismatch { key: CredentialKey },
    #[error(
        "credential version does not match the recorded version: expected {}, got {}",
        .expected.get(),
        .actual.get()
    )]
    VersionMismatch {
        expected: CredentialVersion,
        actual: CredentialVersion,
    },
    #[error("rotated credential version must be newer than current version")]
    RotationVersionNotNewer,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("credential metadata must describe an active credential: {status}")]
pub struct InactiveCredentialMetadataError {
    pub status: CredentialStatus,
}

pub(crate) fn ensure_active_metadata(metadata: &CredentialMetadata) -> Result<(), InactiveCredentialMetadataError> {
    let status = metadata.status();
    if status != CredentialStatus::Active {
        return Err(InactiveCredentialMetadataError { status });
    }
    Ok(())
}

/// Holds a command to the identity its stream recorded.
pub(crate) fn ensure_recorded_identity(
    recorded: &CredentialIdentity,
    command: &CredentialIdentity,
) -> Result<(), CredentialDecideError> {
    if recorded != command {
        return Err(CredentialDecideError::IdentityMismatch { key: command.key() });
    }
    Ok(())
}

/// Holds a command to the identity and version its stream recorded.
pub(crate) fn ensure_recorded_ref(
    recorded: &CredentialRef,
    command: &CredentialRef,
) -> Result<(), CredentialDecideError> {
    ensure_recorded_identity(recorded.identity(), command.identity())?;
    if recorded.version() != command.version() {
        return Err(CredentialDecideError::VersionMismatch {
            expected: recorded.version(),
            actual: command.version(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
