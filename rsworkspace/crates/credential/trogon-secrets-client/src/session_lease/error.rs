pub use SessionLeaseRefusalError as SessionLeaseRefusalReason;
use trogonai_proto::sealing::v1::SealingLeaseRefusal;

/// Why a Session lease call produced no usable grant.
///
/// Variants never carry raw grant material, data keys, or sealed boxes.
#[derive(Clone, Debug, thiserror::Error)]
pub enum SessionLeaseError {
    #[error("session lease permission does not allow this operation")]
    PermissionDenied,
    #[error("session seal leases require exactly one unit")]
    UnitsNotOne,
    #[error("requested series is not this client's SESSION_EVENTS series")]
    SeriesMismatch,
    #[error("session lease request could not be encoded within bounds")]
    RequestTooLarge,
    #[error("session lease request failed")]
    Request,
    #[error("session invalidation watch is unavailable")]
    WatchUnavailable,
    #[error("session lease request timed out")]
    Timeout,
    #[error("session lease reply was missing or malformed")]
    MalformedReply,
    #[error("session lease was refused")]
    Refused(SessionLeaseRefusalReason),
    #[error("session lease grant could not be opened with the pinned service xkey")]
    Unseal,
    #[error("session lease grant did not match the request")]
    GrantMismatch,
    #[error("session lease grant predates the holder's invalidation watermark")]
    StaleInvalidation,
    #[error("session lease lifetime had already elapsed on the monotonic clock")]
    Expired,
    #[error("session lease grant named a non-zero stream cutover sequence")]
    UnsupportedCutover,
}

/// Caller-visible refusal reasons from `SealingLeaseFailure`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseRefusalError {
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

impl SessionLeaseRefusalError {
    pub(crate) fn from_wire(reason: SealingLeaseRefusal) -> Option<Self> {
        match reason {
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_NOT_GRANTED => Some(Self::NotGranted),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_SERIES_NOT_READY => Some(Self::SeriesNotReady),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_UNKNOWN_KEY_REF => Some(Self::UnknownKeyRef),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_KEY_USE_DENIED => Some(Self::KeyUseDenied),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_PROVIDER_UNAVAILABLE => Some(Self::ProviderUnavailable),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_INTEGRITY_FAILURE => Some(Self::IntegrityFailure),
            SealingLeaseRefusal::SEALING_LEASE_REFUSAL_UNSPECIFIED => None,
        }
    }
}
