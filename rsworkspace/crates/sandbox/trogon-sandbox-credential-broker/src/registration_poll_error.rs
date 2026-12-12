use trogon_workload_registration::{RegistrationError, RegistrationProjectionError};

/// Why a grant registration scope's live snapshot could not be used; the scope is withdrawn until a read succeeds.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RegistrationPollError {
    #[error("registration read timed out")]
    Timeout,
    #[error("registration bucket is unavailable")]
    Bucket(#[source] async_nats::jetstream::context::KeyValueError),
    #[error("registration stream metadata is unavailable")]
    Information(#[source] async_nats::jetstream::stream::InfoError),
    #[error("registration entry is unavailable")]
    Entry(#[source] async_nats::jetstream::stream::LastRawMessageError),
    #[error("registration stream is not the protected profile the producer provisions")]
    Stream(#[source] RegistrationError),
    #[error("registration stream was recreated; restart the broker once the new stream is trusted")]
    Incarnation,
    #[error("registration stream went back to an earlier entry")]
    Revision,
    #[error("registration entry was deleted or purged")]
    Removed,
    #[error("registration snapshot is invalid")]
    Projection(#[source] RegistrationProjectionError),
    #[error("registration snapshot rolls back one already accepted")]
    Rollback,
}
