use trogon_team::tool_permission::{
    ToolPermissionDecision, ToolPermissionPhase as Phase, ToolPermissionState, ToolPermissionStatus as Status,
    UnixMillis,
};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::SessionToolPermission;

use super::Operation;

pub(super) fn decision(value: Option<&str>) -> Result<ToolPermissionDecision, Error> {
    match value {
        Some("approve_once") => Ok(ToolPermissionDecision::ApproveOnce),
        Some("deny") => Ok(ToolPermissionDecision::Deny),
        _ => Err(Error::InvalidInput),
    }
}

pub(super) fn project(
    operation: &Operation,
    state: &ToolPermissionState,
    now: UnixMillis,
) -> Result<SessionToolPermission, Error> {
    let (status, decision) = match state.status_at(now) {
        Status::Missing => return Err(Error::NotFound),
        Status::Pending => ("pending", None),
        Status::Approved => ("approved", Some("approve_once")),
        Status::Denied => ("denied", Some("deny")),
        Status::Withdrawn => ("withdrawn", None),
        Status::Consumed => ("consumed", None),
        Status::Expired => ("expired", None),
    };
    let expires_at = match state.phase() {
        Phase::Missing => return Err(Error::NotFound),
        Phase::Pending { expires_at, .. }
        | Phase::Approved { expires_at, .. }
        | Phase::Denied { expires_at, .. }
        | Phase::Consumed { expires_at, .. }
        | Phase::Withdrawn { expires_at, .. } => expires_at,
    };
    let scope = operation.stream.scope();
    Ok(SessionToolPermission {
        handoff_id: Some(operation.handoff_id.clone()),
        operation_id: Some(operation.id.clone()),
        request_id: Some(operation.request_id.clone()),
        revision: state.revision(),
        expires_at_ms: Some(expires_at.get()),
        state: Some(status.to_owned()),
        decision: decision.map(str::to_owned),
        operation_name: Some(operation.name.clone()),
        operation_sha256: Some(scope.operation_digest.to_vec()),
        arguments_sha256: Some(scope.arguments_digest.to_vec()),
    })
}
