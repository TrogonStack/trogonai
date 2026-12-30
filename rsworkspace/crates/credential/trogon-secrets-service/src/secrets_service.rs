#[cfg(feature = "connector-authority")]
mod gateway_oauth;

use std::future::Future;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_audit::{AuditWriter, JetStreamSink, Stamper, WriterConfig};
use trogon_secret_store::{OpenBaoLoginError, OpenBaoReleaseReader};
use trogon_std::EpochClock;
use trogon_std::fs::SystemFs;
use trogon_std::time::SystemClock;
use trogon_std::uuid::UuidV7Generator;

#[cfg(feature = "connector-authority")]
use crate::broker::admission::{
    AdmissionError, ReadySessionEgressContext, SessionEgressContext, SessionEgressContextSource, SessionEgressQuery,
};
#[cfg(feature = "connector-authority")]
use crate::broker::startup::NativeConnectorExchange;
#[cfg(feature = "connector-authority")]
use crate::broker::{BrokerStartupError, NativeStoredOAuthStartupInputs};
#[cfg(feature = "connector-authority")]
use trogon_decider_runtime::StreamRead;
#[cfg(feature = "connector-authority")]
use trogon_session_plan::ReadyPlanIdentity;
#[cfg(feature = "connector-authority")]
use trogon_session_store::{ReadyPlanAuthority, SessionFactCodec, SessionKey};

use super::account_identity::{AccountIdentityAuthority, AccountIdentityKeys, AccountIdentityProbeSealer};
use super::authorization_code_custody::{
    AuthorizationCodeAdmission, AuthorizationCodeEffect, AuthorizationCodeStage, ExchangeStateBinder,
    NativeCodeExchange, NativeCodeExchangeError, SealedAuthorizationCodeOpener, SealedVerifierOpener,
};
use super::broker::ports::{BrokerAdmission, CustodyAdmission, CustodyMaterial, KeyPolicy};
use super::broker::{BrokerStores, NativeBroker, NativeBrokerPorts};
use super::broker_nats::{self, BrokerEndpoint, BrokerNatsError};
use super::capsule::{CapsuleAdmission, CapsuleCipher, CapsuleServer, CapsuleServiceRegistry};
use super::constants::{
    INVALIDATION_STREAM, NATS_CONNECT_TIMEOUT, OPENBAO_LOGIN_RETRY_INITIAL, OPENBAO_LOGIN_RETRY_MAX,
};
use super::custody_startup::NativeCustody;
use super::login_retry::LoginRetry;
use super::session_lease_issuer::NativeSessionLeaseIssuer;
use super::session_lease_issuer::SessionLeaseBackendReconciliation;
use super::stage_custody::{StageAuthority, StageMaterial};
use super::{
    AdmissionLimit, CredentialRelease, InvalidationPublisher, InvalidationStream, JetStreamCredentialStates,
    ReleaseServer, ReleaseSources, SecretsServiceError, ServiceConfig, WriterReleaseAudit, XkeySealer,
};
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};

/// The secrets service as the binary runs it: the release core wired to the
/// credential stream, OpenBao, and the audit stream, behind the release
/// endpoint, beside the publisher announcing each revocation on the
/// invalidation stream.
#[derive(Debug)]
pub struct SecretsService {
    config: ServiceConfig,
    sources: ReleaseSources,
}

/// A gateway-only host has no Session plan reader and cannot serve a Session grant.
#[cfg(feature = "connector-authority")]
pub(crate) struct GatewayOnly;

#[cfg(feature = "connector-authority")]
impl SessionEgressContextSource for GatewayOnly {
    async fn context(&self, _: &SessionEgressQuery) -> Result<SessionEgressContext, AdmissionError> {
        Err(AdmissionError::Denied("gateway host does not serve sessions"))
    }
}

impl SecretsService {
    pub fn new(config: ServiceConfig, sources: ReleaseSources) -> Self {
        Self { config, sources }
    }

    /// Connects to NATS, finds the credential stream, checks the invalidation
    /// stream, then logs in to OpenBao while the invalidation publisher starts
    /// listening on the credential stream, both before it opens its audit
    /// chain and joins the release queue group, so a service that cannot
    /// reach any of them never takes a release, and the revocation of every
    /// value it releases reaches the publisher's durable, which reads only
    /// the events appended after it was created. The invalidation stream is
    /// checked against [`InvalidationStream`] with the configured replicas
    /// and never created: a value released by a service that cannot announce
    /// its revocation would outlive the revocation. A login OpenBao refuses
    /// is retried, with a wait that doubles after each refusal up to a cap,
    /// until OpenBao accepts it (ADR#0023 Decision 3).
    ///
    /// It then serves releases and publishes invalidation notices until
    /// `shutdown`, or until either stops on its own, which stops the other
    /// too, so the service exits whole rather than release values whose
    /// revocation would go unannounced (ADR#0074). Last, it drains the audit
    /// records the releases it answered left behind. A `shutdown` that comes
    /// while it still looks for a stream, logs in, or starts listening returns
    /// without serving.
    ///
    /// # Errors
    ///
    /// Returns [`SecretsServiceError`] when the NATS settings cannot be used,
    /// the credential stream cannot be read, the invalidation stream is
    /// missing or would weaken a guarantee, the OpenBao settings cannot be
    /// used for the AppRole login, the invalidation publisher cannot start
    /// listening, or the release endpoint, the invalidation publisher, or the
    /// audit writer stops before `shutdown`.
    pub async fn run(self, shutdown: CancellationToken) -> Result<(), SecretsServiceError> {
        self.run_services(shutdown, |_, _, stopping| async move {
            stopping.cancelled().await;
            Ok(())
        })
        .await
    }

    /// Serves the dedicated Session lease issuer beside releases.
    ///
    /// `issuer_client` must be a separately authenticated broker connection for
    /// this issuer. Ordinary entry points refuse when `session_lease` is enabled
    /// so an opted-in inventory cannot start without this path.
    pub async fn run_with_session_lease_issuer<C, H, T, V, M, R>(
        self,
        issuer: NativeSessionLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>,
        issuer_client: async_nats::Client,
        monitor_client: async_nats::Client,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        C: CurrentTokenSetKey + 'static,
        H: TokenSetKeyHistory + 'static,
        T: TenantKeyTierSource + 'static,
        V: KeyAdmissionView + 'static,
        M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
        R: SessionLeaseBackendReconciliation + 'static,
    {
        self.run_services_for_policy(
            shutdown,
            crate::SessionLeaseStartup::Enabled(issuer.policy().clone()),
            move |_, limit, stopping| async move {
                issuer
                    .serve(issuer_client, monitor_client, limit, stopping)
                    .await
                    .map_err(SecretsServiceError::SessionLeaseIssuer)
            },
        )
        .await
    }

    /// Serve a configured broker under the same startup and shutdown boundary
    /// as credential releases and revocation publishing.
    pub async fn run_with_broker(
        self,
        endpoint: Arc<impl BrokerEndpoint>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError> {
        self.run_services(shutdown, |client, limit, stopping| async move {
            broker_nats::serve(client, endpoint, limit, stopping)
                .await
                .map_err(SecretsServiceError::Broker)
        })
        .await
    }

    /// Serves the operator-assembled native broker beside releases.
    pub async fn run_with_native_broker(
        self,
        broker: NativeBroker,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError> {
        self.run_services(shutdown, move |client, limit, stopping| async move {
            broker
                .serve(client, limit, stopping)
                .await
                .map_err(SecretsServiceError::Broker)
        })
        .await
    }

    /// Serves the native broker and dedicated Session lease issuer beside releases.
    ///
    /// `issuer_client` must be a separately authenticated broker connection for
    /// this issuer. Ordinary entry points refuse when `session_lease` is enabled
    /// so an opted-in inventory cannot start without this path or
    /// [`Self::run_with_session_lease_issuer`]. Broker and issuer share one
    /// shutdown boundary: either stopping cancels the other and the service
    /// returns after draining releases.
    pub async fn run_with_native_broker_and_session_lease_issuer<C, H, T, V, M, R>(
        self,
        broker: NativeBroker,
        issuer: NativeSessionLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>,
        issuer_client: async_nats::Client,
        monitor_client: async_nats::Client,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        C: CurrentTokenSetKey + 'static,
        H: TokenSetKeyHistory + 'static,
        T: TenantKeyTierSource + 'static,
        V: KeyAdmissionView + 'static,
        M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
        R: SessionLeaseBackendReconciliation + 'static,
    {
        self.run_services_for_policy(
            shutdown,
            crate::SessionLeaseStartup::Enabled(issuer.policy().clone()),
            move |client, limit, stopping| async move {
                let (broker, issuer) = until_either_stops(
                    &stopping,
                    |stop| {
                        Box::pin(async move {
                            broker
                                .serve(client, limit, stop)
                                .await
                                .map_err(SecretsServiceError::Broker)
                        })
                    },
                    |stop| {
                        Box::pin(async move {
                            issuer
                                .serve(issuer_client, monitor_client, limit, stop)
                                .await
                                .map_err(SecretsServiceError::SessionLeaseIssuer)
                        })
                    },
                )
                .await;
                broker?;
                issuer
            },
        )
        .await
    }

    /// Assembles live authorities from the same protected histories the native broker serves.
    pub async fn run_with_native_broker_ports<A, C, M, K, F>(
        self,
        broker: NativeBroker,
        assemble: impl FnOnce(async_nats::jetstream::Context, BrokerStores) -> F,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
    {
        self.run_services(shutdown, move |client, limit, stopping| async move {
            broker
                .serve_with_ports(client, limit, stopping, assemble)
                .await
                .map_err(SecretsServiceError::Broker)
        })
        .await
    }

    /// Serves stored-OAuth acquisition and refresh over the native Broker transport.
    #[cfg(feature = "connector-authority")]
    pub async fn run_with_native_stored_oauth<R, T, A, H>(
        self,
        broker: NativeBroker,
        sessions: ReadySessionEgressContext<
            impl StreamRead<SessionKey> + 'static,
            impl ReadyPlanAuthority<PlanIdentity = ReadyPlanIdentity> + 'static,
            impl SessionFactCodec + 'static,
            impl SessionEgressContextSource + 'static,
        >,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
        T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
        A: crate::broker_material::ClientAuthenticationSource + 'static,
        H: crate::provider_grants::ProviderHttp + Clone,
    {
        self.run_stored_oauth(broker, sessions, inputs, shutdown).await
    }

    /// Serves gateway model grants without requiring any Session runtime or plan.
    /// The host supplies live personal project access and the same custody and
    /// refresh inputs as a Session-capable broker.
    #[cfg(feature = "connector-authority")]
    pub async fn run_with_gateway_stored_oauth<R, T, A, H>(
        self,
        broker: NativeBroker,
        people: Arc<dyn trogon_connector_control::operator_admission::ActionAuthority>,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
        T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
        A: crate::broker_material::ClientAuthenticationSource + 'static,
        H: crate::provider_grants::ProviderHttp + Clone,
    {
        let broker = broker.with_personal_project_authority(people)?;
        self.run_stored_oauth(broker, GatewayOnly, inputs, shutdown).await
    }

    #[cfg(feature = "connector-authority")]
    async fn run_stored_oauth<R, T, A, H>(
        self,
        broker: NativeBroker,
        sessions: impl SessionEgressContextSource + 'static,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
        T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
        A: crate::broker_material::ClientAuthenticationSource + 'static,
        H: crate::provider_grants::ProviderHttp + Clone,
    {
        let serve_broker = stored_oauth_runner(&self, broker, sessions, inputs)?;
        self.run_services(shutdown, move |client, limit, stopping| async move {
            serve_broker(client, limit, stopping).await
        })
        .await
    }

    /// Serves Connector consent and code exchange beside stored-OAuth acquisition and recovery.
    #[cfg(feature = "connector-authority")]
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_native_stored_oauth_and_exchange<R, T, A, H, SA, SM, I, IK, IX, IC, CR>(
        self,
        broker: NativeBroker,
        sessions: ReadySessionEgressContext<
            impl StreamRead<SessionKey> + 'static,
            impl ReadyPlanAuthority<PlanIdentity = ReadyPlanIdentity> + 'static,
            impl SessionFactCodec + 'static,
            impl SessionEgressContextSource + 'static,
        >,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        capsule_admission: impl CapsuleAdmission,
        capsule_cipher: CapsuleCipher,
        custody: NativeCustody<SA, SM, I, IK, IX, IC, CR>,
        exchange: NativeCodeExchange<
            impl AuthorizationCodeAdmission + 'static,
            impl SealedAuthorizationCodeOpener + 'static,
            impl SealedVerifierOpener + 'static,
            impl ExchangeStateBinder + 'static,
            impl AuthorizationCodeEffect + 'static,
            impl AuthorizationCodeStage + 'static,
        >,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
        T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
        A: crate::broker_material::ClientAuthenticationSource + 'static,
        H: crate::provider_grants::ProviderHttp + Clone,
        SA: StageAuthority + 'static,
        SM: StageMaterial + 'static,
        I: AccountIdentityAuthority + 'static,
        IK: AccountIdentityKeys + 'static,
        IX: AccountIdentityProbeSealer + 'static,
        IC: EpochClock + 'static,
        CR: CapsuleServiceRegistry + 'static,
    {
        let serve_broker = stored_oauth_runner(&self, broker, sessions, inputs)?;
        self.run_connector_exchange(
            move |client, limit, stopping| async move { serve_broker(client, limit, stopping).await },
            capsule_admission,
            capsule_cipher,
            custody,
            exchange,
            shutdown,
        )
        .await
    }

    /// Serves personal gateway grants, refresh recovery and Connector consent without a Session host.
    /// Pass the matching capsule and exchange returned by
    /// [`open_code_exchange`](crate::broker::startup::NativeConnectorStartup::open_code_exchange).
    #[cfg(feature = "connector-authority")]
    pub async fn run_with_gateway_stored_oauth_and_exchange<R, T, A, H, SA, SM, I, IK, IX, IC, CR>(
        self,
        broker: NativeBroker,
        people: Arc<dyn trogon_connector_control::operator_admission::ActionAuthority>,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        custody: NativeCustody<SA, SM, I, IK, IX, IC, CR>,
        exchange: NativeConnectorExchange<
            impl AuthorizationCodeAdmission + 'static,
            impl AuthorizationCodeEffect + 'static,
            impl AuthorizationCodeStage + 'static,
        >,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
        T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
        A: crate::broker_material::ClientAuthenticationSource + 'static,
        H: crate::provider_grants::ProviderHttp + Clone,
        SA: StageAuthority + 'static,
        SM: StageMaterial + 'static,
        I: AccountIdentityAuthority + 'static,
        IK: AccountIdentityKeys + 'static,
        IX: AccountIdentityProbeSealer + 'static,
        IC: EpochClock + 'static,
        CR: CapsuleServiceRegistry + 'static,
    {
        let broker = broker.with_personal_project_authority(people)?;
        let serve_broker = stored_oauth_runner(&self, broker, GatewayOnly, inputs)?;
        self.run_connector_exchange(
            move |client, limit, stopping| async move { serve_broker(client, limit, stopping).await },
            exchange.capsule_admission,
            exchange.capsule_cipher,
            custody,
            exchange.exchange,
            shutdown,
        )
        .await
    }

    /// Serves the native broker and protected PKCE endpoints under one shutdown boundary.
    pub async fn run_with_native_broker_and_capsules<A, C, M, K, F>(
        self,
        broker: NativeBroker,
        assemble: impl FnOnce(async_nats::jetstream::Context, BrokerStores) -> F,
        capsule_admission: impl CapsuleAdmission,
        capsule_cipher: CapsuleCipher,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
    {
        let capsule = CapsuleStartup {
            admission: capsule_admission,
            cipher: capsule_cipher,
            sealer: self.sources.sealer.clone(),
        };
        self.run_services(shutdown, move |client, limit, stopping| {
            serve_native_broker_and_capsules(client, limit, stopping, broker, assemble, capsule)
        })
        .await
    }

    /// Serves the native Broker, PKCE, stage and identity routes alongside
    /// credential releases. If any required route fails, its siblings stop and
    /// the service returns that failure after draining releases.
    pub async fn run_with_native_connector<A, C, M, K, F, SA, SM, I, IK, IX, IC, R>(
        self,
        broker: NativeBroker,
        assemble: impl FnOnce(async_nats::jetstream::Context, BrokerStores) -> F,
        capsule_admission: impl CapsuleAdmission,
        capsule_cipher: CapsuleCipher,
        custody: NativeCustody<SA, SM, I, IK, IX, IC, R>,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
        SA: StageAuthority + 'static,
        SM: StageMaterial + 'static,
        I: AccountIdentityAuthority + 'static,
        IK: AccountIdentityKeys + 'static,
        IX: AccountIdentityProbeSealer + 'static,
        IC: EpochClock + 'static,
        R: CapsuleServiceRegistry + 'static,
    {
        let capsule = CapsuleStartup {
            admission: capsule_admission,
            cipher: capsule_cipher,
            sealer: self.sources.sealer.clone(),
        };
        self.run_services(shutdown, move |client, limit, stopping| async move {
            let broker_client = client.clone();
            let (broker, custody) = until_either_stops(
                &stopping,
                |stop| {
                    Box::pin(serve_native_broker_and_capsules(
                        broker_client,
                        limit,
                        stop,
                        broker,
                        assemble,
                        capsule,
                    ))
                },
                |stop| Box::pin(custody.serve(client, limit, stop)),
            )
            .await;
            broker?;
            custody.map_err(SecretsServiceError::NativeCustody)
        })
        .await
    }

    /// Serves authorization-code exchange beside the native Connector routes.
    /// Exchange shares the running PKCE server's custody and all routes drain
    /// under the same shutdown boundary.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_with_native_connector_exchange<A, C, M, K, F, SA, SM, I, IK, IX, IC, R>(
        self,
        broker: NativeBroker,
        assemble: impl FnOnce(async_nats::jetstream::Context, BrokerStores) -> F,
        capsule_admission: impl CapsuleAdmission,
        capsule_cipher: CapsuleCipher,
        custody: NativeCustody<SA, SM, I, IK, IX, IC, R>,
        exchange: NativeCodeExchange<
            impl AuthorizationCodeAdmission + 'static,
            impl SealedAuthorizationCodeOpener + 'static,
            impl SealedVerifierOpener + 'static,
            impl ExchangeStateBinder + 'static,
            impl AuthorizationCodeEffect + 'static,
            impl AuthorizationCodeStage + 'static,
        >,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
        SA: StageAuthority + 'static,
        SM: StageMaterial + 'static,
        I: AccountIdentityAuthority + 'static,
        IK: AccountIdentityKeys + 'static,
        IX: AccountIdentityProbeSealer + 'static,
        IC: EpochClock + 'static,
        R: CapsuleServiceRegistry + 'static,
    {
        self.run_connector_exchange(
            move |client, limit, stop| async move {
                broker
                    .serve_with_ports(client, limit, stop, assemble)
                    .await
                    .map_err(SecretsServiceError::Broker)
            },
            capsule_admission,
            capsule_cipher,
            custody,
            exchange,
            shutdown,
        )
        .await
    }

    async fn run_connector_exchange<F, SA, SM, I, IK, IX, IC, R>(
        self,
        serve_broker: impl FnOnce(async_nats::Client, AdmissionLimit, CancellationToken) -> F,
        capsule_admission: impl CapsuleAdmission,
        capsule_cipher: CapsuleCipher,
        custody: NativeCustody<SA, SM, I, IK, IX, IC, R>,
        exchange: NativeCodeExchange<
            impl AuthorizationCodeAdmission + 'static,
            impl SealedAuthorizationCodeOpener + 'static,
            impl SealedVerifierOpener + 'static,
            impl ExchangeStateBinder + 'static,
            impl AuthorizationCodeEffect + 'static,
            impl AuthorizationCodeStage + 'static,
        >,
        shutdown: CancellationToken,
    ) -> Result<(), SecretsServiceError>
    where
        F: Future<Output = Result<(), SecretsServiceError>>,
        SA: StageAuthority + 'static,
        SM: StageMaterial + 'static,
        I: AccountIdentityAuthority + 'static,
        IK: AccountIdentityKeys + 'static,
        IX: AccountIdentityProbeSealer + 'static,
        IC: EpochClock + 'static,
        R: CapsuleServiceRegistry + 'static,
    {
        let sealer = self.sources.sealer.clone();
        self.run_services(shutdown, move |client, limit, stopping| {
            Box::pin(async move {
                let context = async_nats::jetstream::new(client.clone());
                let capsule = tokio::select! {
                    biased;
                    () = stopping.cancelled() => return Ok(()),
                    result = Box::pin(CapsuleServer::bind_protected(
                        client.clone(), &context, capsule_admission, capsule_cipher, sealer, SystemClock, limit,
                    )) => result.map_err(SecretsServiceError::Capsule)?,
                };
                let exchange = tokio::select! {
                    biased;
                    () = stopping.cancelled() => return Ok(()),
                    result = Box::pin(exchange.bind(client.clone(), capsule.shared_custody(), limit)) => result?,
                };
                let broker_client = client.clone();
                let (custody_ready, wait_for_custody) = tokio::sync::oneshot::channel();
                let ((broker, capsule), (custody, exchange)) = until_either_stops(
                    &stopping,
                    |stop| {
                        Box::pin(async move {
                            until_either_stops(
                                &stop,
                                |stop| Box::pin(serve_broker(broker_client, limit, stop)),
                                |stop| Box::pin(capsule.run(stop)),
                            )
                            .await
                        })
                    },
                    |stop| {
                        Box::pin(async move {
                            until_either_stops(
                                &stop,
                                |stop| {
                                    Box::pin(custody.serve_with_ready(client, limit, stop, || {
                                        let _ = custody_ready.send(());
                                    }))
                                },
                                |stop| async move {
                                    tokio::select! {
                                        biased;
                                        () = stop.cancelled() => return Ok(()),
                                        ready = wait_for_custody => {
                                            if ready.is_err() {
                                                return Ok(());
                                            }
                                        }
                                    }
                                    exchange.run(stop).await
                                },
                            )
                            .await
                        })
                    },
                )
                .await;
                broker?;
                capsule.map_err(SecretsServiceError::Capsule)?;
                custody.map_err(SecretsServiceError::NativeCustody)?;
                exchange.map_err(NativeCodeExchangeError::Route)?;
                Ok(())
            })
        })
        .await
    }

    async fn run_services<F>(
        self,
        shutdown: CancellationToken,
        run_native: impl FnOnce(async_nats::Client, AdmissionLimit, CancellationToken) -> F,
    ) -> Result<(), SecretsServiceError>
    where
        F: Future<Output = Result<(), SecretsServiceError>>,
    {
        self.run_services_for_policy(shutdown, crate::SessionLeaseStartup::Disabled, run_native)
            .await
    }

    async fn run_services_for_policy<F>(
        self,
        shutdown: CancellationToken,
        session_lease_served: crate::SessionLeaseStartup,
        run_native: impl FnOnce(async_nats::Client, AdmissionLimit, CancellationToken) -> F,
    ) -> Result<(), SecretsServiceError>
    where
        F: Future<Output = Result<(), SecretsServiceError>>,
    {
        let Self { config, sources } = self;
        ensure_session_lease_entry_point(&config, session_lease_served)?;
        let client = trogon_nats::connect(&config.nats, NATS_CONNECT_TIMEOUT)
            .await
            .map_err(SecretsServiceError::Connect)?;
        let jetstream = async_nats::jetstream::new(client.clone());
        let static_history = if sources.policies.has_static() {
            Some(tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                result = crate::provider_key::History::open(jetstream.clone()) =>
                    result.map_err(SecretsServiceError::StaticHistory)?,
            })
        } else {
            None
        };
        // Static-only deployments have no ingress stream or invalidation consumer.
        let stream = if sources.policies.needs_credential_stream() {
            let stream = tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                stream = jetstream.get_stream(config.credential_stream.as_str()) => stream,
            }
            .map_err(|source| SecretsServiceError::CredentialStream {
                stream: config.credential_stream.clone(),
                source,
            })?;
            let invalidation = tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                invalidation = jetstream.get_stream(INVALIDATION_STREAM) => invalidation,
            }
            .map_err(SecretsServiceError::InvalidationStream)?;
            InvalidationStream::validate(config.invalidation_stream_replicas, &invalidation.cached_info().config)
                .map_err(SecretsServiceError::InvalidationStreamMismatch)?;
            Some(stream)
        } else {
            None
        };
        let login = || async {
            let ca_pem = config.openbao_ca_pem(&SystemFs).map_err(OpenBaoLoginError::Config)?;
            OpenBaoReleaseReader::login_with_ca(
                config.openbao_address.as_str(),
                config.openbao_address.transport(),
                config.openbao_mount.clone(),
                sources.approle.clone(),
                config.child_tokens.clone(),
                ca_pem.as_deref(),
            )
            .await
        };
        let log_in = async {
            LoginRetry::new(OPENBAO_LOGIN_RETRY_INITIAL, OPENBAO_LOGIN_RETRY_MAX)
                .log_in(&shutdown, login)
                .await
                .map_err(SecretsServiceError::OpenBaoLogin)
        };
        let listen = async {
            let Some(stream) = stream.clone() else {
                return Ok(None);
            };
            InvalidationPublisher::new(stream, jetstream.clone(), sources.tenant_owners.clone())
                .listen(&shutdown)
                .await
                .map_err(SecretsServiceError::Publish)
        };
        let (Some(store), publisher) = tokio::try_join!(log_in, listen)? else {
            return Ok(());
        };
        if stream.is_some() && publisher.is_none() {
            return Ok(());
        }
        let stamper = Stamper::new(SystemClock, UuidV7Generator);
        let writer = AuditWriter::new(
            JetStreamSink::with_defaults(jetstream),
            config.audit,
            WriterConfig::default(),
            &stamper,
        );
        let drain_shutdown = CancellationToken::new();
        let drain = writer.spawn_drain(drain_shutdown.clone());
        let mut release = CredentialRelease::new(
            sources.tenant_owners,
            sources.policies,
            stream.map(JetStreamCredentialStates::new),
            store,
            WriterReleaseAudit::new(writer),
            sources.sealer,
            SystemClock,
        );
        if let Some(history) = static_history {
            release = release.with_static_history(history);
        }
        let admission_limit = config.admission_limit.get();
        info!(
            credential_stream = %config.credential_stream,
            admission_limit,
            "the secrets service is serving releases"
        );
        let server = ReleaseServer::new(client.clone(), Arc::new(release), config.admission_limit);
        let ((served, published), native) = until_either_stops(
            &shutdown,
            |stopping| async move {
                until_either_stops(
                    &stopping,
                    |stop_releases| server.run(stop_releases),
                    |stop_invalidation| async move {
                        match publisher {
                            Some(publisher) => publisher.run(stop_invalidation).await,
                            None => {
                                stop_invalidation.cancelled().await;
                                Ok(())
                            }
                        }
                    },
                )
                .await
            },
            |stopping| run_native(client, config.admission_limit, stopping),
        )
        .await;

        drain_shutdown.cancel();
        let drained = drain.await;
        served.map_err(SecretsServiceError::Serve)?;
        published.map_err(SecretsServiceError::Publish)?;
        native?;
        drained.map_err(SecretsServiceError::AuditDrain)
    }
}

#[cfg(feature = "connector-authority")]
fn stored_oauth_runner<E, R, T, A, H>(
    service: &SecretsService,
    broker: NativeBroker,
    sessions: E,
    inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
) -> Result<
    impl std::ops::AsyncFnOnce(async_nats::Client, AdmissionLimit, CancellationToken) -> Result<(), SecretsServiceError>
    + use<E, R, T, A, H>,
    BrokerStartupError,
>
where
    E: SessionEgressContextSource + 'static,
    R: trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport + Clone + 'static,
    T: trogon_key_custody::OpenBaoTokenSource + Clone + 'static,
    A: crate::broker_material::ClientAuthenticationSource + 'static,
    H: crate::provider_grants::ProviderHttp + Clone,
{
    let connector = broker.connector_startup()?;
    let config = service.config.clone();
    let approle = service.sources.approle.clone();
    let reply_sealer = service.sources.sealer.clone();
    Ok(async move |client, limit, stopping: CancellationToken| {
        let (start_recovery, ready) = tokio::sync::oneshot::channel();
        let (broker, recovery) = until_either_stops(
            &stopping,
            |stop| {
                Box::pin(
                    broker.serve_with_ports(client, limit, stop, move |_, stores| async move {
                        let (ports, recovery) = connector
                            .open_stored_oauth_runtime(&config, approle, stores, sessions, inputs, reply_sealer)
                            .await?;
                        let _ = start_recovery.send(recovery);
                        Ok(ports)
                    }),
                )
            },
            |stop| async move {
                let worker = tokio::select! {
                    biased;
                    () = stop.cancelled() => return Ok(()),
                    worker = ready => match worker {
                        Ok(worker) => worker,
                        Err(_) => return Ok(()),
                    },
                };
                worker.run(stop).await
            },
        )
        .await;
        broker.map_err(SecretsServiceError::Broker)?;
        recovery.map_err(SecretsServiceError::NativeOAuthRecovery)
    })
}

struct CapsuleStartup<A> {
    admission: A,
    cipher: CapsuleCipher,
    sealer: XkeySealer,
}

async fn serve_native_broker_and_capsules<A, C, M, K, F>(
    client: async_nats::Client,
    limit: AdmissionLimit,
    stopping: CancellationToken,
    broker: NativeBroker,
    assemble: impl FnOnce(async_nats::jetstream::Context, BrokerStores) -> F,
    startup: CapsuleStartup<impl CapsuleAdmission>,
) -> Result<(), SecretsServiceError>
where
    A: BrokerAdmission + 'static,
    A::Lease: 'static,
    C: CustodyAdmission + 'static,
    M: CustodyMaterial + 'static,
    K: KeyPolicy + 'static,
    F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
{
    let context = async_nats::jetstream::new(client.clone());
    let capsule = tokio::select! {
        biased;
        () = stopping.cancelled() => return Ok(()),
        result = CapsuleServer::bind_protected(
            client.clone(), &context, startup.admission, startup.cipher, startup.sealer, SystemClock, limit,
        ) => result.map_err(SecretsServiceError::Capsule)?,
    };
    let (broker, capsule) = until_either_stops(
        &stopping,
        |stop| Box::pin(broker.serve_with_ports(client, limit, stop, assemble)),
        |stop| capsule.run(stop),
    )
    .await;
    broker.map_err(SecretsServiceError::Broker)?;
    capsule.map_err(SecretsServiceError::Capsule)
}

/// Runs the release endpoint and the invalidation publisher until `shutdown`,
/// and tells each to stop as soon as the other returns. A part that returns
/// before `shutdown` has stopped on its own, and the service must exit rather
/// than keep half of itself running: releasing without announcing
/// revocations, or announcing for a service that no longer releases while it
/// looks healthy.
async fn until_either_stops<S, P>(
    shutdown: &CancellationToken,
    serve: impl FnOnce(CancellationToken) -> S,
    publish: impl FnOnce(CancellationToken) -> P,
) -> (S::Output, P::Output)
where
    S: Future,
    P: Future,
{
    let stopping = shutdown.child_token();
    let served = serve(stopping.clone());
    let published = publish(stopping.clone());
    tokio::join!(
        async {
            let served = served.await;
            stopping.cancel();
            served
        },
        async {
            let published = published.await;
            stopping.cancel();
            published
        },
    )
}

fn ensure_session_lease_entry_point(
    config: &ServiceConfig,
    session_lease_served: crate::SessionLeaseStartup,
) -> Result<(), SecretsServiceError> {
    if config.journal_lease_boot_file.is_some() {
        return Err(SecretsServiceError::JournalLeaseStartupRequired);
    }
    if config.session_lease != session_lease_served {
        return Err(SecretsServiceError::SessionLeasePolicyMismatch);
    }
    Ok(())
}

mod configured;
#[cfg(feature = "connector-authority")]
mod journal_startup;

#[cfg(test)]
mod tests;
