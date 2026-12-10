use trogon_decider::{Decider, Decision, Events, SnapshotCadence, WritePrecondition};
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{AttemptNumber, AttemptNumberError, ConnectionResourceName, FileImportId, RequesterRef};
use super::state::{AttemptStatus, FileImportState, attempt_status};

/// Opens the attempt after `failed_attempt`. `failed_attempt` is the attempt
/// the caller last saw fail; the retry opens a new attempt only while that
/// attempt is still the latest one and it failed, so a replayed retry answers
/// success with no events instead of opening a second new attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryFileImport {
    pub file_import_id: FileImportId,
    pub requester: RequesterRef,
    pub failed_attempt: AttemptNumber,
    /// Replacement connection, honored only when `failed_attempt` failed with
    /// `CONNECTION_UNAVAILABLE`.
    pub connection: Option<ConnectionResourceName>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RetryFileImportError {
    /// The latest attempt is not `failed_attempt`, or it has not failed. Success
    /// with no events.
    #[error("file import '{file_import_id}' has nothing to retry after attempt {failed_attempt}")]
    NoChange {
        file_import_id: FileImportId,
        failed_attempt: AttemptNumber,
    },
    #[error("file import '{file_import_id}' does not exist")]
    NotFound { file_import_id: FileImportId },
    #[error("requester '{requester}' is not a requester of file import '{file_import_id}'")]
    UnknownRequester {
        file_import_id: FileImportId,
        requester: RequesterRef,
    },
    #[error(transparent)]
    AttemptsExhausted(#[from] AttemptNumberError),
}

impl RetryFileImportError {
    /// Whether the command succeeded without appending events.
    pub fn is_no_change(&self) -> bool {
        matches!(self, Self::NoChange { .. })
    }
}

impl Decider for RetryFileImport {
    type StreamId = FileImportId;
    type State = FileImportState;
    type Event = v1alpha1::FileImportEvent;
    type DecideError = RetryFileImportError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;
    const SNAPSHOT_CADENCE: SnapshotCadence = crate::constants::COMMAND_SNAPSHOT_CADENCE;

    fn stream_id(&self) -> &Self::StreamId {
        &self.file_import_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if !state.is_requested() {
            return Err(RetryFileImportError::NotFound {
                file_import_id: command.file_import_id.clone(),
            });
        }
        if !state.has_requester(&command.requester) {
            return Err(RetryFileImportError::UnknownRequester {
                file_import_id: command.file_import_id.clone(),
                requester: command.requester.clone(),
            });
        }
        let retries_floor = state.latest_attempt().is_some_and(|latest| {
            latest.number == command.failed_attempt.get() && matches!(attempt_status(latest), AttemptStatus::Failed(_))
        });
        if !retries_floor {
            return Err(RetryFileImportError::NoChange {
                file_import_id: command.file_import_id.clone(),
                failed_attempt: command.failed_attempt,
            });
        }
        let next = command.failed_attempt.next()?;

        let file_import_id = command.file_import_id.to_proto();
        let mut events = Vec::with_capacity(2);
        if let Some(connection) = &command.connection
            && state.latest_failed_for_connection()
            && !state.has_connection(connection)
        {
            events.push(v1alpha1::FileImportEvent {
                event: v1alpha1::FileImportConnectionChanged {
                    file_import_id: file_import_id.clone().into(),
                    requester_ref: command.requester.to_proto().into(),
                    connection: connection.to_proto().into(),
                }
                .into(),
            });
        }
        events.push(v1alpha1::FileImportEvent {
            event: v1alpha1::FileImportRetried {
                file_import_id: file_import_id.into(),
                requester_ref: command.requester.to_proto().into(),
                attempt: next.get(),
            }
            .into(),
        });
        Ok(Decision::events(Events::from_vec(events).ok_or(
            RetryFileImportError::NoChange {
                file_import_id: command.file_import_id.clone(),
                failed_attempt: command.failed_attempt,
            },
        )?))
    }
}

#[cfg(test)]
mod tests;
