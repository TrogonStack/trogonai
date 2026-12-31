//! The worker's and the sweeper's commands as wire messages, each with the
//! command id a redelivery reuses.
//!
//! The id is a UUIDv5 over what the command asserts, so the same delivery
//! sending the same command again derives the same event ids, and JetStream's
//! duplicate window drops the second append.

use std::time::Duration;

use buffa::MessageField;
use chrono::{DateTime, Utc};
use trogon_decider_runtime::CommandId;
use trogon_files_domain::domain::{
    AbandonmentCause, AttemptNumber, ClaimCheck, DeliveryBudget, FileImportId, RecordableFailureReason,
};
use trogonai_base_proto::convert::{duration_from_std, timestamp_from_datetime};
use trogonai_files_proto::imports::v1alpha1;
use uuid::Uuid;

/// A command ready to send, with the id its redeliveries reuse.
#[derive(Debug, Clone, PartialEq)]
pub struct WireCommand<M> {
    pub message: M,
    pub command_id: CommandId,
}

#[derive(Debug, thiserror::Error)]
#[error("delivery budget {0:?} does not fit a protobuf Duration")]
pub struct BudgetOutOfRangeError(Duration);

pub fn start_attempt(
    file_import_id: &FileImportId,
    attempt: AttemptNumber,
    started_at: DateTime<Utc>,
    budget: DeliveryBudget,
) -> Result<WireCommand<v1alpha1::StartFileImportAttempt>, BudgetOutOfRangeError> {
    let delivery_budget =
        duration_from_std(budget.as_duration()).map_err(|_| BudgetOutOfRangeError(budget.as_duration()))?;
    Ok(WireCommand {
        message: v1alpha1::StartFileImportAttempt {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            attempt: attempt.get(),
            started_at: MessageField::some(timestamp_from_datetime(&started_at)),
            delivery_budget: MessageField::some(delivery_budget),
        },
        command_id: command_id("start", file_import_id, attempt, &[]),
    })
}

pub fn record_stored(
    file_import_id: &FileImportId,
    attempt: AttemptNumber,
    claim_check: &ClaimCheck,
    size: u64,
    media_type: Option<String>,
    stored_at: DateTime<Utc>,
) -> WireCommand<v1alpha1::RecordFileStored> {
    WireCommand {
        message: v1alpha1::RecordFileStored {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            attempt: attempt.get(),
            claim_check: MessageField::some(claim_check.to_proto()),
            size,
            media_type,
            stored_at: MessageField::some(timestamp_from_datetime(&stored_at)),
        },
        command_id: command_id(
            "stored",
            file_import_id,
            attempt,
            &[claim_check.storage_ref().as_str().as_bytes()],
        ),
    }
}

pub fn record_failure(
    file_import_id: &FileImportId,
    attempt: AttemptNumber,
    reason: RecordableFailureReason,
    detail: Option<String>,
) -> WireCommand<v1alpha1::RecordFileFetchFailure> {
    let reason_code = reason.reason().to_proto_enum() as i32;
    WireCommand {
        message: v1alpha1::RecordFileFetchFailure {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            attempt: attempt.get(),
            reason: reason.reason().to_proto(),
            detail,
        },
        command_id: command_id("failed", file_import_id, attempt, &[&reason_code.to_be_bytes()]),
    }
}

pub fn abandon_attempt(
    file_import_id: &FileImportId,
    attempt: AttemptNumber,
    observed_at: DateTime<Utc>,
    cause: AbandonmentCause,
) -> WireCommand<v1alpha1::AbandonFileImportAttempt> {
    WireCommand {
        message: v1alpha1::AbandonFileImportAttempt {
            file_import_id: MessageField::some(file_import_id.to_proto()),
            attempt: attempt.get(),
            observed_at: MessageField::some(timestamp_from_datetime(&observed_at)),
            cause: cause.to_proto(),
        },
        command_id: command_id(
            "abandoned",
            file_import_id,
            attempt,
            &[&cause.to_proto().to_i32().to_be_bytes()],
        ),
    }
}

fn command_id(kind: &str, file_import_id: &FileImportId, attempt: AttemptNumber, extra: &[&[u8]]) -> CommandId {
    let mut key = Vec::new();
    for part in [
        b"trogonai.files.imports".as_slice(),
        kind.as_bytes(),
        file_import_id.as_str().as_bytes(),
        &attempt.get().to_be_bytes(),
    ]
    .into_iter()
    .chain(extra.iter().copied())
    {
        key.extend_from_slice(&(part.len() as u64).to_be_bytes());
        key.extend_from_slice(part);
    }
    CommandId::new(Uuid::new_v5(&Uuid::NAMESPACE_OID, &key))
}

#[cfg(test)]
mod tests;
