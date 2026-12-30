use trogonai_proto::sealing::v1::SealingLeaseRefusal;

/// Caller-visible refusal reasons shared by stream-lease holders.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KnownLeaseRefusal {
    NotGranted,
    SeriesNotReady,
    UnknownKeyRef,
    KeyUseDenied,
    ProviderUnavailable,
    IntegrityFailure,
}

impl KnownLeaseRefusal {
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
