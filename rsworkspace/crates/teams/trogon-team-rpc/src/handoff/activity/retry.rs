//! A lost receipt leaves the outcome unknown even after an attachment expires.
//! Require explicit detachment and a separate decision for each further attempt.
use super::{
    ControlCommand, ControlError, ControlHandoffRequest, ControlHandoffResponse, Error, HandoffActivity, Host,
    TeamCaller, TeamScope, forwards::Row, retirement,
};
use trogon_decider_runtime::PrincipalKind;

pub(super) fn requested(request: &ControlHandoffRequest) -> Option<u32> {
    match request.action.as_deref()? {
        "approve_turn_2" => Some(2),
        "approve_turn_3" => Some(3),
        _ => None,
    }
}

pub(super) fn project(row: &mut Row<'_>, approved: Option<u32>) {
    let entry = &mut row.entry;
    let (Some(id), Some(used @ (1 | 2))) = (entry.handoff_id.as_deref(), entry.reserved_turns) else {
        return;
    };
    if entry.status.as_deref() != Some("prepared") || !retirement::unresolved(row.recipient, row.outbox, id) {
        return;
    }
    entry.status = Some(
        if approved == Some(used + 1) {
            "turn_retry_approved"
        } else if retirement::detached(row.recipient) {
            "turn_retry_ready"
        } else {
            "turn_reserved"
        }
        .into(),
    );
}

fn control_error(error: ControlError) -> Error {
    match error {
        ControlError::Conflict => Error::Conflict,
        ControlError::Invalid => Error::InvalidInput,
        ControlError::Unavailable => Error::Unavailable,
    }
}

impl Host {
    // The preparation write lock excludes enrollment, reply, acknowledgment
    // and reservation until the control append is durable.
    pub(super) async fn approve_retry(
        &self,
        caller: &TeamCaller,
        scope: &TeamScope,
        team: &str,
        entry: HandoffActivity,
        request: ControlHandoffRequest,
        attempt: u32,
    ) -> Result<ControlHandoffResponse, Error> {
        if !self.require_turn_retry_approval || caller.principal().kind() != PrincipalKind::Person {
            return Err(Error::Denied);
        }
        let id = entry.handoff_id.as_deref().ok_or(Error::InvalidHistory)?;
        let command = ControlCommand {
            actor: caller.principal().id().as_str().to_owned(),
            expected_revision: request.expected_revision.ok_or(Error::InvalidInput)?,
            request_id: request.request_id.ok_or(Error::InvalidInput)?,
            action: request.action.ok_or(Error::InvalidInput)?,
            reason: request.reason.ok_or(Error::InvalidInput)?,
        };
        if command.reason.chars().any(char::is_control) || command.request_id.chars().any(char::is_control) {
            return Err(Error::InvalidInput);
        }
        self.admin(caller, scope).await?;
        if entry.revision != Some(command.expected_revision) {
            // Replaying the exact signed request after a lost response
            // returns current activity without authorizing a later attempt.
            self.controls
                .check_applied(&self.project.value, team, id, &command)
                .await
                .map_err(control_error)?;
            return Ok(ControlHandoffResponse { entry: entry.into() });
        }
        if entry.status.as_deref() != Some("turn_retry_ready") || entry.reserved_turns != Some(attempt - 1) {
            return Err(Error::Conflict);
        }
        self.controls
            .decide(&self.project.value, team, id, command)
            .await
            .map_err(control_error)?;
        let current = self.directory(Some(team)).await?;
        let entry = self.handoff(team, id, &current).await?;
        Ok(ControlHandoffResponse { entry: entry.into() })
    }
}
