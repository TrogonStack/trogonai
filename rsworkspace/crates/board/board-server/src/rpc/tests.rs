use super::service_error;
use board_domain::task::TaskError;
use connectrpc::ErrorCode;

#[test]
fn task_errors_are_typed_not_internal() {
    for (error, code) in [
        (TaskError::InvalidDuration, ErrorCode::InvalidArgument),
        (TaskError::InvalidActor, ErrorCode::InvalidArgument),
        (TaskError::InvalidReason, ErrorCode::InvalidArgument),
        (TaskError::InvalidSession, ErrorCode::InvalidArgument),
        (TaskError::InvalidDependencies, ErrorCode::InvalidArgument),
        (TaskError::InvalidState, ErrorCode::FailedPrecondition),
        (TaskError::StaleLease, ErrorCode::FailedPrecondition),
        (TaskError::ClaimHeld, ErrorCode::FailedPrecondition),
        (TaskError::ClaimAssigned, ErrorCode::FailedPrecondition),
        (TaskError::ClaimWaiting, ErrorCode::FailedPrecondition),
        (TaskError::ClaimBlocked, ErrorCode::FailedPrecondition),
        (TaskError::ClaimFinished, ErrorCode::FailedPrecondition),
        (TaskError::TooManyAttempts, ErrorCode::FailedPrecondition),
    ] {
        let failure = service_error(anyhow::Error::new(error).context("claim"));
        assert_eq!(failure.code, code, "{error}");
        assert_eq!(failure.message.as_deref(), Some(error.to_string().as_str()));
    }
}

#[test]
fn invalid_permission_in_a_thread_is_an_invalid_argument() {
    let error = board_domain::thread::ThreadError::Task(TaskError::InvalidPermission);
    assert_eq!(service_error(error.into()).code, ErrorCode::InvalidArgument);
}
