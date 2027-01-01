use crate::execution_error::ExecutionError;
use crate::history_error::HistoryError;
use trogon_decider_runtime::PrincipalIdError;
use trogon_peer::{AttachError, EnrollError, PeerValueError};
use trogonai_peers_proto::v1alpha1;

use crate::EnrollmentField;

pub type EnrollExecutionError<ReadError, AppendError> = ExecutionError<EnrollError, ReadError, AppendError>;

#[derive(Debug, thiserror::Error)]
pub enum EnrollServiceError<ReadError, AppendError> {
    #[error(transparent)]
    Time(#[from] trogon_peer::PeerTimeError),
    #[error("peer enrollment is outside the injected store tenant scope")]
    Scope,
    #[error("peer attachment changed during resume: {0}")]
    ResumeGuard(#[source] trogon_peer::HeartbeatError),
    #[error("peer resume attachment reference is invalid: {0}")]
    ResumeReference(#[source] PeerValueError),
    #[error("peer enrollment field {field} is missing")]
    MissingInput { field: EnrollmentField },
    #[error("invalid peer enrollment field {field}: {source}")]
    InvalidInput {
        field: EnrollmentField,
        #[source]
        source: PeerValueError,
    },
    #[error("trusted peer owner cannot form a command principal: {0}")]
    Principal(#[from] PrincipalIdError),
    #[error("peer attachment execution failed: {0}")]
    Attach(#[source] ExecutionError<AttachError, HistoryError<ReadError>, AppendError>),
    #[error("peer history read failed: {0}")]
    History(#[source] HistoryError<ReadError>),
    #[error("peer enrollment execution failed: {0}")]
    Execution(#[source] EnrollExecutionError<ReadError, AppendError>),
}

pub type EnrollResult<ReadError, AppendError> =
    Result<v1alpha1::EnrollResponse, EnrollServiceError<ReadError, AppendError>>;
