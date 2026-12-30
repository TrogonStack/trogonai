//! Fail-closed outcomes for handoff journal operator configuration.

/// Why production handoff journal wiring was refused.
#[derive(Debug, thiserror::Error)]
pub enum HandoffJournalConfigError {
    #[error("could not read the handoff journal configuration")]
    Read(#[source] std::io::Error),
    #[error("handoff journal configuration is invalid")]
    Parse,
    #[error("handoff journal {role} requires an explicit authenticated TLS identity")]
    InvalidIdentity { role: &'static str },
    #[error("handoff journal identities must not reuse credentials across roles")]
    SharedCredentials,
    #[error("handoff journal pins require distinct writer principals and distinct issuer keys")]
    Pins,
    #[error("handoff journal configuration refuses ambient NATS_TLS_DISABLED")]
    TlsDisabled,
    #[error("handoff journal protected storage could not connect")]
    StorageConnection,
    #[error("handoff journal storage inbox prefix is invalid")]
    StorageInbox,
}
