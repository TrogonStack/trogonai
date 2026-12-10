//! Conversions from the `trogonai.files.imports.v1alpha1` command messages to
//! the validated commands. Every field is parsed into its value object here, so
//! a decider never sees an unchecked wire value.

use buffa::{MessageField, ProtoBox};
use chrono::{DateTime, Utc};
use trogonai_proto::convert::{datetime_from_timestamp, std_from_duration};
use trogonai_proto::files::imports::v1alpha1;

use super::domain::{
    AbandonmentCause, AbandonmentCauseError, AttemptNumber, AttemptNumberError, ClaimCheck, ClaimCheckError,
    ConnectionResourceName, ConnectionResourceNameError, DeclaredFile, DeliveryBudget, DeliveryBudgetError,
    FetchFailureReasonError, FileImportId, FileImportIdError, ProviderFileRef, ProviderFileRefError, ProviderLocation,
    ProviderLocationError, RecordableFailureReason, RequesterRef, TenantAccount, TextFieldError,
};
use super::{
    AbandonFileImportAttempt, ImportFile, RecordFileFetchFailure, RecordFileStored, RetryFileImport,
    StartFileImportAttempt,
};

/// Why a wire command could not become a validated command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommandWireError {
    #[error("command is missing {0}")]
    Missing(&'static str),
    #[error("{field} is not a valid timestamp")]
    InvalidTimestamp { field: &'static str },
    #[error("delivery_budget is not a valid duration")]
    InvalidDuration,
    #[error("file_import_id '{actual}' is not the id derived from the tenant and provider_ref ('{expected}')")]
    FileImportIdMismatch {
        expected: FileImportId,
        actual: FileImportId,
    },
    #[error(transparent)]
    FileImportId(#[from] FileImportIdError),
    #[error(transparent)]
    ProviderFileRef(#[from] ProviderFileRefError),
    #[error(transparent)]
    ProviderLocation(#[from] ProviderLocationError),
    #[error(transparent)]
    Text(#[from] TextFieldError),
    #[error(transparent)]
    Connection(#[from] ConnectionResourceNameError),
    #[error(transparent)]
    Attempt(#[from] AttemptNumberError),
    #[error(transparent)]
    ClaimCheck(#[from] ClaimCheckError),
    #[error(transparent)]
    FailureReason(#[from] FetchFailureReasonError),
    #[error(transparent)]
    AbandonmentCause(#[from] AbandonmentCauseError),
    #[error(transparent)]
    DeliveryBudget(#[from] DeliveryBudgetError),
}

fn required<'a, T: Default, P: ProtoBox<T>>(
    field: &'a MessageField<T, P>,
    name: &'static str,
) -> Result<&'a T, CommandWireError> {
    field.as_option().ok_or(CommandWireError::Missing(name))
}

fn timestamp<P: ProtoBox<buffa_types::google::protobuf::Timestamp>>(
    field: &MessageField<buffa_types::google::protobuf::Timestamp, P>,
    name: &'static str,
) -> Result<DateTime<Utc>, CommandWireError> {
    datetime_from_timestamp(required(field, name)?).map_err(|_| CommandWireError::InvalidTimestamp { field: name })
}

fn file_import_id<P: ProtoBox<trogonai_proto::files::types_v1alpha1::FileImportId>>(
    field: &MessageField<trogonai_proto::files::types_v1alpha1::FileImportId, P>,
) -> Result<FileImportId, CommandWireError> {
    Ok(FileImportId::try_from(required(field, "file_import_id")?)?)
}

impl ImportFile {
    /// Parses a wire `ImportFile` for `tenant`, refusing an id that is not the
    /// one derived from the tenant and the provider reference.
    pub fn from_wire(value: &v1alpha1::ImportFile, tenant: &TenantAccount) -> Result<Self, CommandWireError> {
        let claimed = file_import_id(&value.file_import_id)?;
        let command = Self::new(
            tenant,
            ProviderFileRef::try_from(required(&value.provider_ref, "provider_ref")?)?,
            value
                .location_hint
                .as_option()
                .map(ProviderLocation::try_from)
                .transpose()?,
            DeclaredFile::try_from(required(&value.declared, "declared")?)?,
            ConnectionResourceName::try_from(required(&value.connection, "connection")?)?,
            RequesterRef::try_from(required(&value.requester_ref, "requester_ref")?)?,
        );
        if command.file_import_id() != &claimed {
            return Err(CommandWireError::FileImportIdMismatch {
                expected: command.file_import_id().clone(),
                actual: claimed,
            });
        }
        Ok(command)
    }
}

impl TryFrom<&v1alpha1::RetryFileImport> for RetryFileImport {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::RetryFileImport) -> Result<Self, Self::Error> {
        Ok(Self {
            file_import_id: file_import_id(&value.file_import_id)?,
            requester: RequesterRef::try_from(required(&value.requester_ref, "requester_ref")?)?,
            failed_attempt: AttemptNumber::new(value.failed_attempt)?,
            connection: value
                .connection
                .as_option()
                .map(ConnectionResourceName::try_from)
                .transpose()?,
        })
    }
}

impl TryFrom<&v1alpha1::StartFileImportAttempt> for StartFileImportAttempt {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::StartFileImportAttempt) -> Result<Self, Self::Error> {
        let budget = std_from_duration(required(&value.delivery_budget, "delivery_budget")?)
            .map_err(|_| CommandWireError::InvalidDuration)?;
        Ok(Self {
            file_import_id: file_import_id(&value.file_import_id)?,
            attempt: AttemptNumber::new(value.attempt)?,
            started_at: timestamp(&value.started_at, "started_at")?,
            delivery_budget: DeliveryBudget::new(budget)?,
        })
    }
}

impl TryFrom<&v1alpha1::RecordFileStored> for RecordFileStored {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::RecordFileStored) -> Result<Self, Self::Error> {
        Ok(Self {
            file_import_id: file_import_id(&value.file_import_id)?,
            attempt: AttemptNumber::new(value.attempt)?,
            claim_check: ClaimCheck::try_from(required(&value.claim_check, "claim_check")?)?,
            size: value.size,
            media_type: value.media_type.clone(),
            stored_at: timestamp(&value.stored_at, "stored_at")?,
        })
    }
}

impl TryFrom<&v1alpha1::RecordFileFetchFailure> for RecordFileFetchFailure {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::RecordFileFetchFailure) -> Result<Self, Self::Error> {
        Ok(Self {
            file_import_id: file_import_id(&value.file_import_id)?,
            attempt: AttemptNumber::new(value.attempt)?,
            reason: RecordableFailureReason::try_from(&value.reason)?,
            detail: value.detail.clone(),
        })
    }
}

impl TryFrom<&v1alpha1::AbandonFileImportAttempt> for AbandonFileImportAttempt {
    type Error = CommandWireError;

    fn try_from(value: &v1alpha1::AbandonFileImportAttempt) -> Result<Self, Self::Error> {
        Ok(Self {
            file_import_id: file_import_id(&value.file_import_id)?,
            attempt: AttemptNumber::new(value.attempt)?,
            observed_at: timestamp(&value.observed_at, "observed_at")?,
            cause: AbandonmentCause::try_from(&value.cause)?,
        })
    }
}

#[cfg(test)]
mod tests;
