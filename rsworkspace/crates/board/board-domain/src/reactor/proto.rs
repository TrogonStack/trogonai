//! Conversions between reactor values and their stored protobuf form.

use buffa::{EnumValue, MessageField};
use trogonai_board_coordination_proto::reactors::{ReactorEventCase, state_v1, v1};

use super::{
    ReactorEvolveError,
    values::{Lane, Pending, Retry, StepCommand, StepOutcome},
};

pub(super) fn issued(lane: &str, after: Option<&str>, pending: &Pending) -> v1::ReactorEvent {
    v1::ReactorEvent {
        event: Some(ReactorEventCase::Issued(Box::new(v1::CommandIssued {
            lane: lane.to_owned(),
            after: after.unwrap_or_default().to_owned(),
            step: pending.step.clone(),
            command: command_to_proto(pending.command).into(),
            command_id: pending.command_id.clone(),
            failures: pending.failures,
            attempt: pending.attempt.clone(),
            lease_until_ms: pending.lease_until_ms,
            retry_floor: pending.retry_floor.unwrap_or_default(),
        }))),
    }
}

pub(super) fn settled(lane: &str, step: &str, outcome: StepOutcome, attempt: Option<&str>) -> v1::ReactorEvent {
    v1::ReactorEvent {
        event: Some(ReactorEventCase::Settled(Box::new(v1::StepSettled {
            lane: lane.to_owned(),
            step: step.to_owned(),
            outcome: outcome_to_proto(outcome).into(),
            attempt: attempt.unwrap_or_default().to_owned(),
        }))),
    }
}

pub(super) fn failed(lane: &str, retry: &Retry, attempt: &str) -> v1::ReactorEvent {
    v1::ReactorEvent {
        event: Some(ReactorEventCase::Failed(Box::new(v1::StepFailed {
            lane: lane.to_owned(),
            step: retry.step.clone(),
            failures: retry.failures,
            next_at_ms: retry.next_at_ms,
            attempt: attempt.to_owned(),
        }))),
    }
}

pub(super) fn pending_from_issued(value: &v1::CommandIssued) -> Result<Pending, ReactorEvolveError> {
    Ok(Pending {
        step: value.step.clone(),
        command: command_from_proto(&value.command)?,
        command_id: value.command_id.clone(),
        failures: value.failures,
        attempt: value.attempt.clone(),
        lease_until_ms: value.lease_until_ms,
        retry_floor: (value.retry_floor > 0).then_some(value.retry_floor),
    })
}

fn command_to_proto(value: StepCommand) -> v1::ReactorCommand {
    match value {
        StepCommand::DeliverOccurrence => v1::ReactorCommand::REACTOR_COMMAND_DELIVER_OCCURRENCE,
        StepCommand::RevokeOccurrence => v1::ReactorCommand::REACTOR_COMMAND_REVOKE_OCCURRENCE,
        StepCommand::CancelOccurrence => v1::ReactorCommand::REACTOR_COMMAND_CANCEL_OCCURRENCE,
        StepCommand::DeliverEvent => v1::ReactorCommand::REACTOR_COMMAND_DELIVER_EVENT,
        StepCommand::DeadLetterEvent => v1::ReactorCommand::REACTOR_COMMAND_DEAD_LETTER_EVENT,
        StepCommand::ImportAttachment => v1::ReactorCommand::REACTOR_COMMAND_IMPORT_ATTACHMENT,
        StepCommand::RetryAttachment => v1::ReactorCommand::REACTOR_COMMAND_RETRY_ATTACHMENT,
        StepCommand::AwaitAttachment => v1::ReactorCommand::REACTOR_COMMAND_AWAIT_ATTACHMENT,
    }
}

fn command_from_proto(value: &EnumValue<v1::ReactorCommand>) -> Result<StepCommand, ReactorEvolveError> {
    match value.as_known() {
        Some(v1::ReactorCommand::REACTOR_COMMAND_DELIVER_OCCURRENCE) => Ok(StepCommand::DeliverOccurrence),
        Some(v1::ReactorCommand::REACTOR_COMMAND_REVOKE_OCCURRENCE) => Ok(StepCommand::RevokeOccurrence),
        Some(v1::ReactorCommand::REACTOR_COMMAND_CANCEL_OCCURRENCE) => Ok(StepCommand::CancelOccurrence),
        Some(v1::ReactorCommand::REACTOR_COMMAND_DELIVER_EVENT) => Ok(StepCommand::DeliverEvent),
        Some(v1::ReactorCommand::REACTOR_COMMAND_DEAD_LETTER_EVENT) => Ok(StepCommand::DeadLetterEvent),
        Some(v1::ReactorCommand::REACTOR_COMMAND_IMPORT_ATTACHMENT) => Ok(StepCommand::ImportAttachment),
        Some(v1::ReactorCommand::REACTOR_COMMAND_RETRY_ATTACHMENT) => Ok(StepCommand::RetryAttachment),
        Some(v1::ReactorCommand::REACTOR_COMMAND_AWAIT_ATTACHMENT) => Ok(StepCommand::AwaitAttachment),
        _ => Err(ReactorEvolveError::Invalid("command")),
    }
}

fn outcome_to_proto(value: StepOutcome) -> v1::StepOutcome {
    match value {
        StepOutcome::Delivered => v1::StepOutcome::STEP_OUTCOME_DELIVERED,
        StepOutcome::Skipped => v1::StepOutcome::STEP_OUTCOME_SKIPPED,
        StepOutcome::Revoked => v1::StepOutcome::STEP_OUTCOME_REVOKED,
        StepOutcome::Canceled => v1::StepOutcome::STEP_OUTCOME_CANCELED,
        StepOutcome::DeadLettered => v1::StepOutcome::STEP_OUTCOME_DEAD_LETTERED,
    }
}

pub(super) fn outcome_from_proto(value: &EnumValue<v1::StepOutcome>) -> Result<StepOutcome, ReactorEvolveError> {
    optional_outcome_from_proto(value)?.ok_or(ReactorEvolveError::Invalid("outcome"))
}

/// An unspecified outcome marks a step the lane observed without settling it.
fn optional_outcome_from_proto(value: &EnumValue<v1::StepOutcome>) -> Result<Option<StepOutcome>, ReactorEvolveError> {
    match value.as_known() {
        Some(v1::StepOutcome::STEP_OUTCOME_UNSPECIFIED) => Ok(None),
        Some(v1::StepOutcome::STEP_OUTCOME_DELIVERED) => Ok(Some(StepOutcome::Delivered)),
        Some(v1::StepOutcome::STEP_OUTCOME_SKIPPED) => Ok(Some(StepOutcome::Skipped)),
        Some(v1::StepOutcome::STEP_OUTCOME_REVOKED) => Ok(Some(StepOutcome::Revoked)),
        Some(v1::StepOutcome::STEP_OUTCOME_CANCELED) => Ok(Some(StepOutcome::Canceled)),
        Some(v1::StepOutcome::STEP_OUTCOME_DEAD_LETTERED) => Ok(Some(StepOutcome::DeadLettered)),
        None => Err(ReactorEvolveError::Invalid("outcome")),
    }
}

pub(super) fn lane_to_proto(id: &str, lane: &Lane) -> state_v1::LaneState {
    state_v1::LaneState {
        lane: id.to_owned(),
        settled: lane.after.as_ref().map_or_else(MessageField::none, |step| {
            MessageField::some(state_v1::SettledStep {
                step: step.clone(),
                outcome: lane
                    .outcome
                    .map_or(v1::StepOutcome::STEP_OUTCOME_UNSPECIFIED, outcome_to_proto)
                    .into(),
            })
        }),
        pending: lane.pending.as_ref().map_or_else(MessageField::none, |pending| {
            MessageField::some(state_v1::PendingCommand {
                step: pending.step.clone(),
                command: command_to_proto(pending.command).into(),
                command_id: pending.command_id.clone(),
                failures: pending.failures,
                attempt: pending.attempt.clone(),
                lease_until_ms: pending.lease_until_ms,
                retry_floor: pending.retry_floor.unwrap_or_default(),
            })
        }),
        retry: lane.retry.as_ref().map_or_else(MessageField::none, |retry| {
            MessageField::some(state_v1::RetryStep {
                step: retry.step.clone(),
                failures: retry.failures,
                next_at_ms: retry.next_at_ms,
            })
        }),
    }
}

pub(super) fn lane_from_proto(value: &state_v1::LaneState) -> Result<Lane, ReactorEvolveError> {
    let settled = value.settled.as_option();
    Ok(Lane {
        after: settled.map(|settled| settled.step.clone()),
        outcome: settled
            .map(|settled| optional_outcome_from_proto(&settled.outcome))
            .transpose()?
            .flatten(),
        pending: value
            .pending
            .as_option()
            .map(|pending| {
                Ok::<_, ReactorEvolveError>(Pending {
                    step: pending.step.clone(),
                    command: command_from_proto(&pending.command)?,
                    command_id: pending.command_id.clone(),
                    failures: pending.failures,
                    attempt: pending.attempt.clone(),
                    lease_until_ms: pending.lease_until_ms,
                    retry_floor: (pending.retry_floor > 0).then_some(pending.retry_floor),
                })
            })
            .transpose()?,
        retry: value.retry.as_option().map(|retry| Retry {
            step: retry.step.clone(),
            failures: retry.failures,
            next_at_ms: retry.next_at_ms,
        }),
    })
}
