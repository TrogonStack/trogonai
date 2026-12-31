use trogon_decider::{Decider, Decision, Events, SnapshotCadence, WritePrecondition};
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{
    ConnectionResourceName, DeclaredFile, FileImportId, ProviderFileRef, ProviderLocation, RequesterRef, TenantAccount,
};
use super::state::{FileImportState, StateInvariantError};
use crate::constants::MAX_IMPORT_BYTES;

/// Asks Files to import a provider file for a requester. The stream id is
/// derived from the tenant and the provider reference, so every request for the
/// same provider file lands on the same `FileImport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFile {
    file_import_id: FileImportId,
    provider_ref: ProviderFileRef,
    location_hint: Option<ProviderLocation>,
    declared: DeclaredFile,
    connection: ConnectionResourceName,
    requester: RequesterRef,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImportFileError {
    /// The import exists, the requester is already in its set and the
    /// connection needs no change. Success with no events.
    #[error("file import '{file_import_id}' already records this request")]
    NoChange { file_import_id: FileImportId },
    #[error("file import '{file_import_id}' was requested for another provider file")]
    ProviderRefMismatch { file_import_id: FileImportId },
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl ImportFileError {
    /// Whether the command succeeded without appending events.
    pub fn is_no_change(&self) -> bool {
        matches!(self, Self::NoChange { .. })
    }

    /// Stable reason code within [`crate::constants::FILES_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NoChange { .. } => "NO_CHANGE",
            Self::ProviderRefMismatch { .. } => "PROVIDER_REF_MISMATCH",
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl ImportFile {
    pub fn new(
        tenant: &TenantAccount,
        provider_ref: ProviderFileRef,
        location_hint: Option<ProviderLocation>,
        declared: DeclaredFile,
        connection: ConnectionResourceName,
        requester: RequesterRef,
    ) -> Self {
        Self {
            file_import_id: FileImportId::derive(tenant, &provider_ref),
            provider_ref,
            location_hint,
            declared,
            connection,
            requester,
        }
    }

    pub fn file_import_id(&self) -> &FileImportId {
        &self.file_import_id
    }

    pub fn provider_ref(&self) -> &ProviderFileRef {
        &self.provider_ref
    }

    pub fn location_hint(&self) -> Option<&ProviderLocation> {
        self.location_hint.as_ref()
    }

    pub fn declared(&self) -> &DeclaredFile {
        &self.declared
    }

    pub fn connection(&self) -> &ConnectionResourceName {
        &self.connection
    }

    pub fn requester(&self) -> &RequesterRef {
        &self.requester
    }
}

impl Decider for ImportFile {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = ImportFileError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let file_import_id = command.file_import_id.to_proto();
        if !state.is_requested() {
            return Ok(Decision::event(v1alpha1::FileImportEvent {
                event: v1alpha1::FileImportRequested {
                    file_import_id: file_import_id.into(),
                    provider_ref: command.provider_ref.to_proto().into(),
                    location_hint: command.location_hint.as_ref().map(ProviderLocation::to_proto).into(),
                    declared: command.declared.to_proto().into(),
                    connection: command.connection.to_proto().into(),
                    requester_ref: command.requester.to_proto().into(),
                    max_bytes: MAX_IMPORT_BYTES,
                    identity_version: Some(FileImportId::IDENTITY_VERSION.into()),
                }
                .into(),
            }));
        }

        state.check_invariants()?;
        if !state.provider_ref()?.same_identity(&command.provider_ref) {
            return Err(ImportFileError::ProviderRefMismatch {
                file_import_id: command.file_import_id.clone(),
            });
        }

        // A known requester means this command, or one indistinguishable from
        // it, was already applied. Deciding the connection again would let a
        // retry restore a connection a later command replaced, so only a
        // command that adds its requester may replace the connection; a known
        // requester replaces it through `RetryFileImport` (ADR#0108, section 5).
        if state.has_requester(&command.requester) {
            return Err(ImportFileError::NoChange {
                file_import_id: command.file_import_id.clone(),
            });
        }
        let shared = v1alpha1::FileImportEvent {
            event: v1alpha1::FileImportShared {
                file_import_id: file_import_id.clone().into(),
                requester_ref: command.requester.to_proto().into(),
            }
            .into(),
        };
        if !state.latest_failed_for_connection()? || state.has_connection(&command.connection) {
            return Ok(Decision::event(shared));
        }
        let changed = v1alpha1::FileImportEvent {
            event: v1alpha1::FileImportConnectionChanged {
                file_import_id: file_import_id.into(),
                requester_ref: command.requester.to_proto().into(),
                connection: command.connection.to_proto().into(),
            }
            .into(),
        };
        Ok(Decision::events(Events::from_first(shared, vec![changed])))
    }
}

#[cfg(test)]
mod tests;
