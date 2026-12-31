use buffa::EnumValue;
use trogonai_proto::files::types_v1alpha1 as file_types;

/// Why an attempt failed (ADR#0108, section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FetchFailureReason {
    NotFound,
    AccessDenied,
    TooLarge,
    UnsupportedSource,
    IntegrityMismatch,
    ConnectionUnavailable,
    CredentialEcho,
    AttemptAbandoned,
    ProviderUnavailable,
    StorageUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FetchFailureReasonError {
    #[error("fetch failure reason {value} is unspecified or unknown")]
    Unknown { value: i32 },
    #[error("ATTEMPT_ABANDONED is recorded only by AbandonFileImportAttempt")]
    ReservedForAbandonment,
}

impl FetchFailureReason {
    /// Whether a user retry can plausibly succeed after this failure. It never
    /// causes an automatic retry.
    pub const fn retryable_by_default(self) -> bool {
        match self {
            Self::IntegrityMismatch
            | Self::ConnectionUnavailable
            | Self::AttemptAbandoned
            | Self::ProviderUnavailable
            | Self::StorageUnavailable => true,
            Self::NotFound | Self::AccessDenied | Self::TooLarge | Self::UnsupportedSource | Self::CredentialEcho => {
                false
            }
        }
    }

    pub const fn to_proto_enum(self) -> file_types::FetchFailureReason {
        match self {
            Self::NotFound => file_types::FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND,
            Self::AccessDenied => file_types::FetchFailureReason::FETCH_FAILURE_REASON_ACCESS_DENIED,
            Self::TooLarge => file_types::FetchFailureReason::FETCH_FAILURE_REASON_TOO_LARGE,
            Self::UnsupportedSource => file_types::FetchFailureReason::FETCH_FAILURE_REASON_UNSUPPORTED_SOURCE,
            Self::IntegrityMismatch => file_types::FetchFailureReason::FETCH_FAILURE_REASON_INTEGRITY_MISMATCH,
            Self::ConnectionUnavailable => file_types::FetchFailureReason::FETCH_FAILURE_REASON_CONNECTION_UNAVAILABLE,
            Self::CredentialEcho => file_types::FetchFailureReason::FETCH_FAILURE_REASON_CREDENTIAL_ECHO,
            Self::AttemptAbandoned => file_types::FetchFailureReason::FETCH_FAILURE_REASON_ATTEMPT_ABANDONED,
            Self::ProviderUnavailable => file_types::FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE,
            Self::StorageUnavailable => file_types::FetchFailureReason::FETCH_FAILURE_REASON_STORAGE_UNAVAILABLE,
        }
    }

    pub fn to_proto(self) -> EnumValue<file_types::FetchFailureReason> {
        EnumValue::from(self.to_proto_enum())
    }
}

impl TryFrom<&EnumValue<file_types::FetchFailureReason>> for FetchFailureReason {
    type Error = FetchFailureReasonError;

    fn try_from(value: &EnumValue<file_types::FetchFailureReason>) -> Result<Self, Self::Error> {
        let unknown = FetchFailureReasonError::Unknown { value: value.to_i32() };
        Ok(match value.as_known().ok_or(unknown)? {
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND => Self::NotFound,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_ACCESS_DENIED => Self::AccessDenied,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_TOO_LARGE => Self::TooLarge,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_UNSUPPORTED_SOURCE => Self::UnsupportedSource,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_INTEGRITY_MISMATCH => Self::IntegrityMismatch,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_CONNECTION_UNAVAILABLE => Self::ConnectionUnavailable,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_CREDENTIAL_ECHO => Self::CredentialEcho,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_ATTEMPT_ABANDONED => Self::AttemptAbandoned,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE => Self::ProviderUnavailable,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_STORAGE_UNAVAILABLE => Self::StorageUnavailable,
            file_types::FetchFailureReason::FETCH_FAILURE_REASON_UNSPECIFIED => return Err(unknown),
        })
    }
}

/// A failure reason the worker may record. `ATTEMPT_ABANDONED` is excluded: only
/// the sweeper records it, through `AbandonFileImportAttempt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RecordableFailureReason(FetchFailureReason);

impl RecordableFailureReason {
    pub fn new(reason: FetchFailureReason) -> Result<Self, FetchFailureReasonError> {
        match reason {
            FetchFailureReason::AttemptAbandoned => Err(FetchFailureReasonError::ReservedForAbandonment),
            reason => Ok(Self(reason)),
        }
    }

    pub const fn reason(self) -> FetchFailureReason {
        self.0
    }
}

impl TryFrom<&EnumValue<file_types::FetchFailureReason>> for RecordableFailureReason {
    type Error = FetchFailureReasonError;

    fn try_from(value: &EnumValue<file_types::FetchFailureReason>) -> Result<Self, Self::Error> {
        Self::new(FetchFailureReason::try_from(value)?)
    }
}

#[cfg(test)]
mod tests;
