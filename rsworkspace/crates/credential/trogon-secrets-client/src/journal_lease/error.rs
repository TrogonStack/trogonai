pub use JournalLeaseRefusalError as JournalLeaseRefusalReason;
use trogonai_proto::sealing::v1::SealingLeaseRefusal;

use crate::sealing_lease_transport::KnownLeaseRefusal;

/// Why a journal lease call produced no usable grant.
///
/// Variants never carry raw grant material, data keys, or sealed boxes.
#[derive(Clone, Debug, thiserror::Error)]
pub enum JournalLeaseError {
    #[error("journal lease permission does not allow this operation")]
    PermissionDenied,
    #[error("journal seal leases require exactly one unit")]
    UnitsNotOne,
    #[error("requested series is not this client's pinned journal series")]
    SeriesMismatch,
    #[error("journal lease request could not be encoded within bounds")]
    RequestTooLarge,
    #[error("journal lease request failed")]
    Request,
    #[error("journal invalidation watch is unavailable")]
    WatchUnavailable,
    #[error("journal lease request timed out")]
    Timeout,
    #[error("journal lease reply was missing or malformed")]
    MalformedReply,
    #[error("journal lease was refused")]
    Refused(JournalLeaseRefusalReason),
    #[error("journal lease grant could not be opened with the pinned service xkey")]
    Unseal,
    #[error("journal lease grant did not match the request")]
    GrantMismatch,
    #[error("journal lease grant predates the holder's invalidation watermark")]
    StaleInvalidation,
    #[error("journal lease lifetime had already elapsed on the monotonic clock")]
    Expired,
    #[error("journal lease grant named a non-zero stream cutover sequence")]
    UnsupportedCutover,
}

/// Caller-visible refusal reasons from `SealingLeaseFailure`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseRefusalError {
    #[error("not granted")]
    NotGranted,
    #[error("series not ready")]
    SeriesNotReady,
    #[error("unknown key ref")]
    UnknownKeyRef,
    #[error("key use denied")]
    KeyUseDenied,
    #[error("provider unavailable")]
    ProviderUnavailable,
    #[error("integrity failure")]
    IntegrityFailure,
}

impl JournalLeaseRefusalError {
    pub(crate) fn from_wire(reason: SealingLeaseRefusal) -> Option<Self> {
        KnownLeaseRefusal::from_wire(reason).map(|reason| match reason {
            KnownLeaseRefusal::NotGranted => Self::NotGranted,
            KnownLeaseRefusal::SeriesNotReady => Self::SeriesNotReady,
            KnownLeaseRefusal::UnknownKeyRef => Self::UnknownKeyRef,
            KnownLeaseRefusal::KeyUseDenied => Self::KeyUseDenied,
            KnownLeaseRefusal::ProviderUnavailable => Self::ProviderUnavailable,
            KnownLeaseRefusal::IntegrityFailure => Self::IntegrityFailure,
        })
    }
}
