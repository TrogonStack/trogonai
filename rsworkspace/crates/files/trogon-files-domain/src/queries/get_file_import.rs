use buffa::MessageField;
use trogonai_proto::files::imports::{FileImportStatusKind, v1alpha1};

use crate::commands::domain::{FileImportId, RequesterRef};
use crate::commands::{AttemptStatus, CommandWireError, FileImportState, StateInvariantError, attempt_status};

/// Reads an import's latest attempt and its status. Board treats this answer as
/// the source of truth and the events only as wake-ups, so the answer always
/// names the latest attempt; outcomes of earlier attempts are stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetFileImport {
    pub file_import_id: FileImportId,
    pub requester: RequesterRef,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GetFileImportError {
    /// The import does not exist, or the requester is not in its requester
    /// set. Both answer the same, so a caller cannot probe other tenants'
    /// imports.
    #[error("file import '{file_import_id}' was not found")]
    NotFound { file_import_id: FileImportId },
    #[error(transparent)]
    CorruptState(#[from] StateInvariantError),
}

impl GetFileImportError {
    /// Stable reason code within [`crate::constants::FILES_ERROR_DOMAIN`].
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "FILE_IMPORT_NOT_FOUND",
            Self::CorruptState(_) => "FILE_IMPORT_STATE_CORRUPT",
        }
    }
}

impl GetFileImport {
    pub fn answer(&self, state: &FileImportState) -> Result<v1alpha1::GetFileImportResponse, GetFileImportError> {
        if !state.is_requested() || !state.has_requester(&self.requester) {
            return Err(GetFileImportError::NotFound {
                file_import_id: self.file_import_id.clone(),
            });
        }
        state.check_invariants()?;
        let latest = state.latest_attempt()?;
        let kind = match attempt_status(latest)? {
            AttemptStatus::Unstarted => {
                FileImportStatusKind::Pending(Box::new(v1alpha1::FileImportPending { started: false }))
            }
            AttemptStatus::Started { .. } => {
                FileImportStatusKind::Pending(Box::new(v1alpha1::FileImportPending { started: true }))
            }
            AttemptStatus::Stored(stored) => FileImportStatusKind::Stored(Box::new(v1alpha1::FileImportStoredStatus {
                claim_check: copy(&stored.claim_check),
                size: stored.size,
                media_type: stored.media_type.clone(),
                stored_at: copy(&stored.stored_at),
            })),
            AttemptStatus::Failed(failed) => FileImportStatusKind::Failed(Box::new(v1alpha1::FileImportFailedStatus {
                reason: failed.reason,
                retryable: failed.retryable,
            })),
        };
        Ok(v1alpha1::GetFileImportResponse {
            file_import_id: self.file_import_id.to_proto().into(),
            status: MessageField::some(v1alpha1::FileImportStatus { kind: Some(kind) }),
            latest_attempt: latest.number,
        })
    }
}

impl TryFrom<&v1alpha1::GetFileImportRequest> for GetFileImport {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::GetFileImportRequest) -> Result<Self, Self::Error> {
        let file_import_id = value
            .file_import_id
            .as_option()
            .ok_or(CommandWireError::Missing("file_import_id"))?;
        let requester = value
            .requester_ref
            .as_option()
            .ok_or(CommandWireError::Missing("requester_ref"))?;
        Ok(Self {
            file_import_id: FileImportId::try_from(file_import_id)?,
            requester: RequesterRef::try_from(requester)?,
        })
    }
}

/// Copies a message field between two storage kinds.
fn copy<T: Clone + Default, P: buffa::ProtoBox<T>, Q: buffa::ProtoBox<T>>(
    field: &MessageField<T, P>,
) -> MessageField<T, Q> {
    field
        .as_option()
        .cloned()
        .map_or_else(MessageField::none, MessageField::some)
}

#[cfg(test)]
mod tests;
