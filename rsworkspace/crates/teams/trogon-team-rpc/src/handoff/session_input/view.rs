use trogon_team::input::{InputPhase, InputState, InputStatus, InputStreamId, SessionInputDecision, UnixMillis};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::SessionInput;

pub(super) fn decision(value: Option<&str>) -> Result<SessionInputDecision, Error> {
    match value {
        Some("correctness") => Ok(SessionInputDecision::Correctness),
        Some("performance") => Ok(SessionInputDecision::Performance),
        Some("security") => Ok(SessionInputDecision::Security),
        Some("decline") => Ok(SessionInputDecision::Decline),
        _ => Err(Error::InvalidInput),
    }
}

pub(super) fn project(stream: &InputStreamId, state: &InputState, now: UnixMillis) -> Result<SessionInput, Error> {
    let status = match state.status_at(now) {
        InputStatus::Missing => return Err(Error::NotFound),
        InputStatus::Pending => "pending",
        InputStatus::Answered => "answered",
        InputStatus::Declined => "declined",
        InputStatus::Withdrawn => "withdrawn",
        InputStatus::Expired => "expired",
    };
    let (expires_at, choice) = match state.phase() {
        InputPhase::Missing => return Err(Error::NotFound),
        InputPhase::Pending { expires_at, .. } | InputPhase::Withdrawn { expires_at, .. } => (expires_at, None),
        InputPhase::Answered {
            decision, expires_at, ..
        } => (
            expires_at,
            match decision {
                SessionInputDecision::Correctness => Some("correctness"),
                SessionInputDecision::Security => Some("security"),
                SessionInputDecision::Performance => Some("performance"),
                SessionInputDecision::Decline => None,
            },
        ),
    };
    // Keep the original answer in history, but do not release a stale instruction.
    let (status, choice) = if choice.is_some() && *expires_at <= now {
        ("expired", None)
    } else {
        (status, choice)
    };
    Ok(SessionInput {
        handoff_id: Some(stream.scope().peer_message_id.as_str().to_owned()),
        request_id: Some(stream.scope().request_id.as_str().to_owned()),
        revision: state.revision(),
        expires_at_ms: Some(expires_at.get()),
        state: Some(status.to_owned()),
        choice: choice.map(str::to_owned),
    })
}
