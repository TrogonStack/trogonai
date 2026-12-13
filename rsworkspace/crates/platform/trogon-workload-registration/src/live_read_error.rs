use crate::{RegistrationError, RegistrationProjectionError};

/// Why a live registration read was not accepted. The reader's caller withdraws the scope until a later read succeeds.
#[derive(Debug, thiserror::Error)]
pub enum LiveReadError {
    #[error("registration connection is unavailable")]
    Disconnected,
    #[error("registration connection was replaced; the stream is re-checked on the next read")]
    Reconnected,
    #[error("registration read timed out")]
    Timeout,
    #[error("registration bucket is unavailable")]
    Bucket(#[source] async_nats::jetstream::context::GetStreamError),
    #[error("registration stream metadata is unavailable")]
    Information(#[source] async_nats::jetstream::stream::InfoError),
    #[error("registration entry is unavailable")]
    Entry(#[source] async_nats::jetstream::stream::LastRawMessageError),
    #[error("registration stream is not the protected profile the producer provisions")]
    Stream(#[source] RegistrationError),
    #[error("registration stream was recreated; restart once the new stream is trusted")]
    Incarnation,
    #[error("registration stream went back to an earlier entry or changed one already read")]
    Revision,
    #[error("registration entry is not an exact scoped put")]
    Removed,
    #[error("registration snapshot is invalid")]
    Projection(#[source] RegistrationProjectionError),
    #[error("registration snapshot rolls back one already accepted")]
    Rollback,
}

impl LiveReadError {
    /// A stable, low-cardinality name for this kind of failure, for logs and metrics.
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Reconnected => "reconnected",
            Self::Timeout => "timeout",
            Self::Bucket(_) | Self::Information(_) | Self::Entry(_) => "transport",
            Self::Stream(_) => "configuration",
            Self::Incarnation => "incarnation",
            Self::Revision => "revision",
            Self::Removed => "removed",
            Self::Projection(_) => "invalid_projection",
            Self::Rollback => "rollback",
        }
    }
}
