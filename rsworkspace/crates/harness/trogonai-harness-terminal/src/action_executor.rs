//! Asking a terminal host for one thing and waiting for what came of it.

use trogonai_harness_host::CancelToken;

use crate::client::{AdmissionError, CompletionKind, Runtime};
use crate::lifecycle::Action;
use crate::message::MessagePayload;
use crate::protocol::ProtocolCapabilities;
use crate::request::ActionRequest;
use crate::result::{ActionOutcome, StructuredError, StructuredErrorCode};
use trogonai_harness_types::SessionId;

/// Runs `request` on `runtime` and answers with what became of it.
///
/// Caller cancellation must reach the exchange itself because `Runtime::drive` can await a
/// reply without returning to this loop.
pub async fn execute(
    runtime: &mut Runtime<'_>,
    cancelled: Option<&CancelToken>,
    request: ActionRequest,
) -> ActionOutcome {
    let action = request.action();
    let session_id = request.authority_session_id().cloned();
    if request.shows_authority().is_err() {
        return failure(action, session_id, StructuredErrorCode::InvalidRequest, false);
    }
    let correlation_id = runtime.next_correlation_id();
    if let Err(error) = runtime.admit_cancellable(correlation_id, request, cancelled) {
        return failure(
            action,
            session_id,
            map_admission_error(error),
            error == AdmissionError::QueueFull,
        );
    }
    let mut cancellation_sent = false;
    loop {
        if let Some(completion) = runtime.take_completion_for(correlation_id) {
            return outcome_of(action, session_id, &completion);
        }
        if !cancellation_sent && cancelled.is_some_and(CancelToken::is_cancelled) {
            runtime.cancel(correlation_id);
            cancellation_sent = true;
            continue;
        }
        runtime.drive().await;
    }
}

/// What a completion for an admitted action amounts to.
///
/// A completion that claims to be a response without carrying one, or carries something that is
/// not a response, is the two sides disagreeing about the protocol rather than a lost session.
fn outcome_of(action: Action, session_id: Option<SessionId>, completion: &crate::client::Completion) -> ActionOutcome {
    if let Some(frame) = &completion.frame {
        if let MessagePayload::Response(outcome) = frame.payload() {
            return outcome.as_ref().clone();
        }
        return failure(action, session_id, StructuredErrorCode::ProtocolIncompatible, false);
    }
    let code = match completion.kind {
        CompletionKind::Cancelled => StructuredErrorCode::Cancelled,
        CompletionKind::Unavailable => {
            if completion.is_missing_capability(ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS) {
                StructuredErrorCode::UnsupportedHost
            } else {
                StructuredErrorCode::ProtocolIncompatible
            }
        }
        CompletionKind::Disconnected => StructuredErrorCode::SessionLost,
        CompletionKind::Response => StructuredErrorCode::ProtocolIncompatible,
    };
    let retryable = completion.kind == CompletionKind::Disconnected && disconnected_action_is_retryable(action);
    failure(action, session_id, code, retryable)
}

/// Whether asking again is safe once the host went away mid-exchange.
///
/// Anything that only reads can be asked again; anything that may already have changed the
/// session cannot, because a lost connection does not say whether it happened.
const fn disconnected_action_is_retryable(action: Action) -> bool {
    match action {
        Action::Read | Action::Screen | Action::Wait | Action::Inspect | Action::List => true,
        Action::Start | Action::Write | Action::Resize | Action::Signal | Action::Close => false,
    }
}

const fn failure(
    action: Action,
    session_id: Option<SessionId>,
    code: StructuredErrorCode,
    retryable: bool,
) -> ActionOutcome {
    ActionOutcome::Failure(StructuredError {
        action,
        code,
        session_id,
        retryable,
    })
}

const fn map_admission_error(error: AdmissionError) -> StructuredErrorCode {
    match error {
        AdmissionError::QueueFull => StructuredErrorCode::CapacityExceeded,
        AdmissionError::TerminalUnavailable => StructuredErrorCode::UnsupportedHost,
        AdmissionError::DuplicateCorrelation | AdmissionError::RuntimeStopping | AdmissionError::WorkerStartFailed => {
            StructuredErrorCode::ProtocolIncompatible
        }
    }
}

#[cfg(test)]
mod tests;
