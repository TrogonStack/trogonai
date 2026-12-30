use async_nats::client::SubscribeError;
use async_nats::jetstream::consumer::StreamError;
use async_nats::jetstream::context::GetStreamError;
use async_nats::jetstream::stream::ConsumerError;
use tokio::task::JoinError;
use trogon_nats::{ConnectError, NatsToken};
use trogon_secret_store::OpenBaoLoginError;

use super::authorization_code_custody::NativeCodeExchangeError;
use super::broker_nats::BrokerNatsError;
use super::capsule::CapsuleServerError;
use super::constants::INVALIDATION_STREAM;
use super::custody_startup::NativeCustodyError;
use super::session_lease_issuer::NativeSessionLeaseIssuerError;
use super::{ConfigSetting, InvalidationPublisherError, InvalidationStreamMismatchError, ReleaseServerError};

/// Why the secrets service refused to start, or stopped serving before it was
/// told to. Either way it exits rather than serve without one of the parts a
/// release needs.
#[derive(Debug, thiserror::Error)]
pub enum SecretsServiceError {
    #[error("the NATS connection {} names cannot be used", ConfigSetting::NatsUrl)]
    Connect(#[source] ConnectError),
    #[error(
        "credential stream {stream}, named by {}, cannot be read",
        ConfigSetting::CredentialStream
    )]
    CredentialStream {
        stream: NatsToken,
        #[source]
        source: GetStreamError,
    },
    #[error("the configured static credential history cannot be opened")]
    StaticHistory(#[source] crate::provider_key::ProviderKeyError),
    /// The service checks the invalidation stream and never creates it, so a
    /// deployment that has not provisioned it cannot announce a revocation.
    #[error(
        "invalidation stream '{INVALIDATION_STREAM}' cannot be read; the secrets service checks it and never creates it"
    )]
    InvalidationStream(#[source] GetStreamError),
    #[error(
        "invalidation stream '{INVALIDATION_STREAM}' would weaken a guarantee holders rely on, checked with the replicas {} asks for",
        ConfigSetting::InvalidationStreamReplicas
    )]
    InvalidationStreamMismatch(#[source] InvalidationStreamMismatchError),
    #[error(
        "the OpenBao {} names cannot be used for the AppRole login",
        ConfigSetting::OpenBaoAddress
    )]
    OpenBaoLogin(#[source] OpenBaoLoginError),
    #[error("the release endpoint stopped serving")]
    Serve(#[source] ReleaseServerError<SubscribeError>),
    #[error("the credential broker stopped serving")]
    Broker(#[source] BrokerNatsError),
    #[error("the native broker could not be configured")]
    BrokerStartup(#[from] crate::broker::BrokerStartupError),
    #[cfg(feature = "connector-authority")]
    #[error("the native OAuth refresh recovery worker could not start or stopped serving")]
    NativeOAuthRecovery(#[source] crate::broker::startup::NativeOAuthRecoveryDeliveryError),
    #[error("the PKCE capsule service could not start or stopped serving")]
    Capsule(#[source] CapsuleServerError),
    #[error("the protected custody service could not start or stopped serving")]
    NativeCustody(#[source] NativeCustodyError),
    #[error("configured journal issuers require the supervised Session and broker startup path")]
    JournalLeaseStartupRequired,
    #[error("the journal lease issuer boot settings are invalid or unavailable")]
    JournalLeaseBoot(#[from] crate::JournalLeaseBootError),
    #[error("could not bind the protected journal invalidation publisher")]
    JournalInvalidation(#[from] trogon_key_custody::journal_invalidation::JournalInvalidationPublisherError),
    #[error("could not verify retained provider journal history")]
    JournalHistory,
    #[error("a journal issuer could not start or stopped serving")]
    JournalIssuer(#[from] crate::journal_lease_issuer::JournalIssuerError),
    #[error("Session lease issuance requires the native broker with connector authority")]
    SessionLeaseBrokerRequired,
    #[error("Session lease issuance requires a dedicated boot file")]
    SessionLeaseBootRequired,
    #[error("the Session issuer and release service must use distinct xkeys")]
    SessionLeaseSharedKey,
    #[error("the Session issuer boot settings are invalid")]
    SessionLeaseBoot(#[from] crate::SessionLeaseBootError),
    #[error("the Session lease issuer could not connect to NATS")]
    SessionLeaseConnect,
    #[error("the Session invalidation monitor could not connect to NATS")]
    SessionMonitorConnect,
    #[error("the Session issuer could not bind protected invalidations")]
    SessionInvalidation(#[from] crate::SessionInvalidationPublishError),
    #[error("the configured Session lease policy must match the installed issuer")]
    SessionLeasePolicyMismatch,
    #[error("the Session lease issuer could not start or stopped serving")]
    SessionLeaseIssuer(#[source] NativeSessionLeaseIssuerError),
    #[error("the authorization-code exchange could not start or stopped serving")]
    NativeCodeExchange(#[from] NativeCodeExchangeError),
    /// A service that can no longer announce revocations stops releasing
    /// values whose revocation would go unannounced (ADR#0074).
    #[error("the invalidation publisher stopped publishing")]
    Publish(#[source] InvalidationPublisherError<ConsumerError, StreamError>),
    #[error("the audit writer stopped before its final drain")]
    AuditDrain(#[source] JoinError),
}
