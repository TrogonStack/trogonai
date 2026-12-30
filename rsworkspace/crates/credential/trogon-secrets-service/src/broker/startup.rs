//! Production assembly for the native Credential Broker.
//!
//! The broker serves only when the operator enables it and names a restore
//! fence in a JetStream context governed separately from the broker
//! histories. Every authority the repository does not own remains an
//! explicit fail-closed port; there is no permissive production default.

use std::future::Future;
use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream::{self, Context};
use tokio_util::sync::CancellationToken;
#[cfg(feature = "connector-authority")]
use trogon_key_custody::openbao_binding_validation::OpenBaoAuthTransport;
#[cfg(feature = "connector-authority")]
use trogon_key_custody::{KeyCustodyRead, OpenBaoTokenScope, OpenBaoTokenSource};
use trogon_nats::ConnectError;
#[cfg(feature = "connector-authority")]
use trogon_secret_store::{
    OpenBaoAppRole, OpenBaoLoginError, OpenBaoStageDestroyer, OpenBaoTokenSetCreator, OpenBaoTokenSetMaterial,
};
#[cfg(feature = "connector-authority")]
use trogon_std::fs::SystemFs;

#[cfg(feature = "connector-authority")]
use connector_authorities::ConnectorAuthorityConfig;

#[cfg(feature = "connector-authority")]
mod connector_authorities;
#[cfg(feature = "connector-authority")]
mod custody;
#[cfg(feature = "connector-authority")]
mod exchange;
#[cfg(all(test, feature = "connector-authority"))]
mod issuer_test_support;
#[cfg(feature = "connector-authority")]
mod journal_issuer_custody;
#[cfg(feature = "connector-authority")]
mod journal_series_init;
#[cfg(feature = "connector-authority")]
mod key_data_plane;
#[cfg(feature = "connector-authority")]
mod ready_sessions;
#[cfg(feature = "connector-authority")]
mod session_issuer_custody;
#[cfg(feature = "connector-authority")]
mod session_sealing;
#[cfg(feature = "connector-authority")]
mod session_series_init;
#[cfg(feature = "connector-authority")]
mod stage_exchange;
#[cfg(feature = "connector-authority")]
pub use connector_authorities::{
    ConnectorAuthorities, ConnectorAuthoritiesError, ConnectorCustodyReaders, NativeCallbackCapsules,
    NativeConnectorCallbacks, NativeOAuthRecovery, NativeOAuthRecoveryDeliveryError, NativeOAuthRecoveryError,
    NativeOAuthRecoveryProgress, NativeOAuthRecoveryWorker, NativeStoredOAuthInputs, NativeStoredOAuthStartupInputs,
};
#[cfg(feature = "connector-authority")]
pub use exchange::{NativeConnectorExchange, NativeConnectorExchangeInputs, NativeConnectorExchangeRoute};
#[cfg(feature = "connector-authority")]
pub use journal_issuer_custody::ConfiguredJournalGenerationCustody;
#[cfg(feature = "connector-authority")]
pub use journal_series_init::{JournalSeriesOperatorError, UnsafeJournalSeriesRestore};
#[cfg(feature = "connector-authority")]
pub use key_data_plane::{ConfiguredKeyDataPlaneTokens, ConfiguredKeyDataPlaneTransport};
#[cfg(feature = "connector-authority")]
pub use session_issuer_custody::ConfiguredSessionGenerationCustody;
#[cfg(feature = "connector-authority")]
pub use session_sealing::{
    ConfiguredSessionFactCodec, ConfiguredSessionOpenKeys, CustodySessionOpenKeys, SessionOpenKeyError,
};
#[cfg(feature = "connector-authority")]
pub use session_series_init::{SessionSeriesOperatorError, UnsafeSessionSeriesRestore};

use super::admission::{NativeAdmission, UnavailableFacts};
use super::custody_runtime::CustodyRuntime;
use super::ports::{BrokerAdmission, CustodyAdmission, CustodyMaterial, KeyPolicy};
use super::store::{BrokerStoreConfig, RestoreFence, RestoreFenceError};
use super::{BrokerRuntime, BrokerStores, CommittedCustody};
use crate::broker_nats::{self, BrokerNatsError};
#[cfg(feature = "connector-authority")]
use crate::broker_token_envelope::CustodyTokenSetEnvelope;
use crate::constants::NATS_CONNECT_TIMEOUT;
use crate::{AdmissionLimit, ReleaseSources, ServiceConfig, StaticTenantOwners};

/// Live authorities assembled against the broker's protected histories.
pub struct NativeBrokerPorts<A, C, M, K> {
    pub admission: A,
    pub custody_admission: C,
    pub material: M,
    pub key_policy: K,
}

/// The operator-supplied parts of a broker that are not request authority.
pub struct NativeBroker {
    stores: BrokerStoreConfig,
    restore_fence: RestoreFence,
    tenants: StaticTenantOwners,
    #[cfg(feature = "connector-authority")]
    connector_authorities: Option<ConnectorAuthorityConfig>,
}

impl NativeBroker {
    pub fn new(stores: BrokerStoreConfig, restore_fence: RestoreFence, tenants: StaticTenantOwners) -> Self {
        Self {
            stores,
            restore_fence,
            tenants,
            #[cfg(feature = "connector-authority")]
            connector_authorities: None,
        }
    }

    /// Captures the configured Connector authority loader for native runtime assembly.
    #[cfg(feature = "connector-authority")]
    pub fn connector_startup(&self) -> Result<NativeConnectorStartup, BrokerStartupError> {
        Ok(NativeConnectorStartup {
            config: self
                .connector_authorities
                .clone()
                .ok_or(BrokerStartupError::ConnectorAuthoritiesNotConfigured)?,
            restore_fence: self.restore_fence.clone(),
            tenants: self.tenants.clone(),
        })
    }

    /// Opens the protected stores and serves the runtime on `client`.
    pub(crate) async fn serve(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
    ) -> Result<(), BrokerNatsError> {
        let broker = Self::new(self.stores, self.restore_fence, self.tenants);
        #[cfg(feature = "connector-authority")]
        if let Some(config) = self.connector_authorities {
            let restore = broker.restore_fence.clone();
            let tenants = broker.tenants.clone();
            return broker
                .serve_with_ports(client, limit, shutdown, |_, stores| async move {
                    let sources = config.open(restore, tenants).await?;
                    Ok(sources.into_native_ports(
                        stores.acquisition,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                    ))
                })
                .await;
        }
        broker
            .serve_with_ports(client, limit, shutdown, |_, _| async {
                Ok(admission_only(NativeAdmission::new(
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                    UnavailableFacts,
                )))
            })
            .await
    }

    pub(crate) async fn serve_with_ports<A, C, M, K, F>(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        assemble: impl FnOnce(Context, BrokerStores) -> F,
    ) -> Result<(), BrokerNatsError>
    where
        A: BrokerAdmission + 'static,
        A::Lease: 'static,
        C: CustodyAdmission + 'static,
        M: CustodyMaterial + 'static,
        K: KeyPolicy + 'static,
        F: Future<Output = Result<NativeBrokerPorts<A, C, M, K>, BrokerNatsError>>,
    {
        let startup = async {
            let jetstream = jetstream::new(client.clone());
            let stores = BrokerStores::open(jetstream.clone(), self.stores).await?;
            let ports = assemble(jetstream, stores.clone()).await?;
            Ok::<_, BrokerNatsError>((stores, ports))
        };
        let (
            stores,
            NativeBrokerPorts {
                admission,
                custody_admission,
                material,
                key_policy,
            },
        ) = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = startup => result?,
        };
        let key_policy = Arc::new(key_policy);
        let custody = CustodyRuntime::new(stores.custody, custody_admission, material, Arc::clone(&key_policy));
        let custody = CommittedCustody::new(stores.acquisition.clone(), custody);
        let runtime = BrokerRuntime::new(
            stores.acquisition,
            admission,
            custody,
            key_policy,
            self.tenants,
            self.restore_fence,
        );
        broker_nats::serve(client, Arc::new(runtime), limit, shutdown).await
    }
}

/// Opens the same protected Connector histories for custom native service assembly.
#[cfg(feature = "connector-authority")]
pub struct NativeConnectorStartup {
    config: ConnectorAuthorityConfig,
    restore_fence: RestoreFence,
    tenants: StaticTenantOwners,
}

/// The scoped OpenBao ports used by staged custody.
#[cfg(feature = "connector-authority")]
pub struct NativeStageTokenSetMaterial {
    pub material: OpenBaoTokenSetMaterial,
    pub creator: OpenBaoTokenSetCreator,
    pub destroyer: OpenBaoStageDestroyer,
}

#[cfg(feature = "connector-authority")]
impl NativeConnectorStartup {
    pub async fn open(self) -> Result<ConnectorAuthorities, ConnectorAuthoritiesError> {
        self.config.open(self.restore_fence, self.tenants).await
    }

    /// Loads the exact app callback pins and public service registrations for code exchange.
    pub fn oauth_callbacks(&self) -> Result<NativeConnectorCallbacks, ConnectorAuthoritiesError> {
        self.config.oauth_callbacks()
    }

    /// Attaches code exchange to the existing Connector-owned attempt history for one project.
    pub async fn open_authorization_attempts(
        &self,
        parent: &trogonai_proto::connections::types::v1alpha1::ProjectResourceParent,
    ) -> Result<impl crate::authorization_code_custody::ConnectorAttemptReader + Clone + use<>, ConnectorAuthoritiesError>
    {
        self.config.open_authorization_attempts(parent).await
    }

    /// Opens the existing Connector attempt, connection, and account-claim histories for stage custody.
    pub async fn open_stage_authority(
        &self,
        tenant: crate::TenantAccount,
        parent: trogonai_proto::connections::types::v1alpha1::ProjectResourceParent,
    ) -> Result<impl crate::stage_custody::StageAuthority + Clone + use<>, ConnectorAuthoritiesError> {
        self.config.open_stage_authority(tenant, parent).await
    }

    /// Binds account-identity admission to the protected project histories and probe worker.
    pub async fn open_account_identity_authority<S>(
        &self,
        tenant: crate::TenantAccount,
        parent: trogonai_proto::connections::types::v1alpha1::ProjectResourceParent,
        stage: crate::stage_custody::StageStore<S>,
    ) -> Result<impl crate::account_identity::AccountIdentityAuthority + use<S>, ConnectorAuthoritiesError>
    where
        S: trogon_decider_runtime::StreamRead<str> + trogon_decider_runtime::StreamAppend<str> + 'static,
    {
        self.config.open_account_identity_authority(tenant, parent, stage).await
    }

    /// Loads the configured lookup keys for one custodial scope and its independent restore fence.
    pub async fn open_account_identity_keys(
        &self,
        scope: crate::account_identity::RegistryScope,
        fs: &(dyn trogon_std::ReadFile + Sync),
    ) -> Result<impl crate::account_identity::AccountIdentityKeys + use<>, ConnectorAuthoritiesError> {
        self.config
            .open_account_identity_keys(scope, self.restore_fence.clone(), fs)
            .await
    }

    /// Assembles stored-OAuth acquisition and recovery against the same protected histories.
    pub async fn open_stored_oauth_runtime<E, R, T, A, H>(
        self,
        service: &ServiceConfig,
        approle: OpenBaoAppRole,
        stores: BrokerStores,
        sessions: E,
        inputs: NativeStoredOAuthStartupInputs<R, T, A, H>,
        reply_sealer: crate::XkeySealer,
    ) -> Result<
        (
            NativeBrokerPorts<
                impl BrokerAdmission<Lease = super::admission::AdmissionLeaseState> + use<E, R, T, A, H>,
                impl CustodyAdmission + use<E, R, T, A, H>,
                impl CustodyMaterial + use<E, R, T, A, H>,
                impl KeyPolicy + use<E, R, T, A, H>,
            >,
            NativeOAuthRecoveryWorker<OpenBaoTokenSetMaterial, CustodyTokenSetEnvelope<R, T>>,
        ),
        BrokerNatsError,
    >
    where
        E: super::admission::SessionEgressContextSource,
        R: OpenBaoAuthTransport + Clone,
        T: OpenBaoTokenSource + Clone,
        A: crate::broker_material::ClientAuthenticationSource,
        H: crate::provider_grants::ProviderHttp + Clone,
    {
        let envelope = self
            .open_token_set_envelope(inputs.key_transport, inputs.key_tokens, inputs.key_timeout)
            .await?;
        let token_sets = self.open_token_set_material(service, approle).await?;
        let authorities = self.open().await?;
        let recovery = authorities.stored_oauth_recovery(stores.clone(), token_sets.clone(), envelope.clone())?;
        let inputs = NativeStoredOAuthInputs {
            token_sets,
            envelope,
            client_authentication: inputs.client_authentication,
            effects: inputs.effects,
            validity: inputs.validity,
        };
        let ports = authorities.into_stored_oauth_ports(stores, sessions, inputs, reply_sealer)?;
        Ok((ports, recovery.open_worker().await?))
    }

    /// Attaches to Key Custody through its configured read-only NATS identity.
    pub async fn open_key_custody(&self) -> Result<KeyCustodyRead, ConnectorAuthoritiesError> {
        self.config.open_key_custody().await
    }

    /// Opens the native Broker's wrapping authority using a Key Custody data-plane identity.
    pub async fn open_token_set_envelope<H, T>(
        &self,
        http: H,
        tokens: T,
        timeout: std::time::Duration,
    ) -> Result<CustodyTokenSetEnvelope<H, T>, BrokerStartupError>
    where
        H: OpenBaoAuthTransport + Clone,
        T: OpenBaoTokenSource + Clone,
    {
        if tokens.scope() != OpenBaoTokenScope::DataPlane {
            return Err(BrokerStartupError::KeyCustodyTokenScope);
        }
        let custody = self.open_key_custody().await?;
        Ok(CustodyTokenSetEnvelope::from_custody_read(
            &custody, http, tokens, timeout,
        ))
    }

    /// Opens the OAuth token-set adapter with its explicitly configured OpenBao child scopes.
    pub async fn open_token_set_material(
        &self,
        service: &ServiceConfig,
        approle: OpenBaoAppRole,
    ) -> Result<OpenBaoTokenSetMaterial, BrokerStartupError> {
        let scopes = self
            .config
            .token_set_material()
            .ok_or(BrokerStartupError::MissingTokenSetChildScopes)?;
        let ca_pem = service
            .openbao_ca_pem(&SystemFs)
            .map_err(|error| BrokerStartupError::TokenSetLogin(OpenBaoLoginError::Config(error)))?;
        OpenBaoTokenSetMaterial::login_with_scopes_and_ca(
            service.openbao_address.as_str(),
            service.openbao_address.transport(),
            service.openbao_mount.clone(),
            approle,
            scopes.read.clone(),
            scopes.write.clone(),
            ca_pem.as_deref(),
        )
        .await
        .map_err(BrokerStartupError::TokenSetLogin)
    }

    /// Opens stage material with separate creation and staged-destruction child scopes.
    pub async fn open_stage_token_set_material(
        &self,
        service: &ServiceConfig,
        approle: OpenBaoAppRole,
    ) -> Result<NativeStageTokenSetMaterial, BrokerStartupError> {
        let create_scope = self
            .config
            .token_set_material()
            .and_then(|scopes| scopes.create.clone())
            .ok_or(BrokerStartupError::MissingTokenSetCreateScope)?;
        let destroy_scope = self
            .config
            .token_set_material()
            .and_then(|scopes| scopes.destroy.clone())
            .ok_or(BrokerStartupError::MissingTokenSetDestroyScope)?;
        let material = self.open_token_set_material(service, approle).await?;
        let creator = material.creator(create_scope);
        let destroyer = material.stage_destroyer(destroy_scope);
        Ok(NativeStageTokenSetMaterial {
            material,
            creator,
            destroyer,
        })
    }
}

fn admission_only<A>(admission: A) -> NativeBrokerPorts<A, UnavailableFacts, UnavailableFacts, UnavailableFacts> {
    NativeBrokerPorts {
        admission,
        custody_admission: UnavailableFacts,
        material: UnavailableFacts,
        key_policy: UnavailableFacts,
    }
}

/// Why the operator's broker configuration could not be assembled.
#[derive(Debug, thiserror::Error)]
pub enum BrokerStartupError {
    #[error("the broker is enabled without a restore-fence NATS connection")]
    RestoreNotConfigured,
    #[error("could not connect to the restore-fence NATS")]
    RestoreConnect(#[source] ConnectError),
    #[error("could not open the independently governed restore fence")]
    RestoreFence(#[source] RestoreFenceError),
    #[cfg(feature = "connector-authority")]
    #[error("could not load the Connector authority configuration")]
    ConnectorAuthorities(#[from] ConnectorAuthoritiesError),
    #[cfg(feature = "connector-authority")]
    #[error("native Connector assembly requires the Connector authority configuration")]
    ConnectorAuthoritiesNotConfigured,
    #[cfg(feature = "connector-authority")]
    #[error("native Key Custody requires an OpenBao data-plane token source")]
    KeyCustodyTokenScope,
    #[cfg(feature = "connector-authority")]
    #[error("native Key Custody requires an explicit workload JWT file and request timeout")]
    MissingKeyCustodyDataPlane,
    #[cfg(feature = "connector-authority")]
    #[error("the configured Session history cannot bind an authenticated fact codec")]
    SessionSealing(#[source] trogon_session_store::SessionSealingConfigError),
    #[cfg(feature = "connector-authority")]
    #[error("could not bind Session generation custody for the configured Session lease policy")]
    SessionGenerationCustody(#[source] crate::session_generation_custody::SessionGenerationCustodyError),
    #[cfg(feature = "connector-authority")]
    #[error("could not bind Journal generation custody for the authorized tenant and journal store")]
    JournalGenerationCustody(#[source] crate::journal_generation_custody::JournalGenerationCustodyError),
    #[cfg(feature = "connector-authority")]
    #[error("the Session lease policy tenant is not present in the authorized tenant owners")]
    UnauthorizedSessionLeaseTenant,
    #[cfg(feature = "connector-authority")]
    #[error("the Journal lease tenant is not present in the authorized tenant owners")]
    UnauthorizedJournalLeaseTenant,
    #[cfg(feature = "connector-authority")]
    #[error("could not load the Key Custody workload JWT")]
    KeyCustodyWorkloadJwt(#[from] trogon_key_custody::data_plane::FileJwtAssertionError),
    #[cfg(feature = "connector-authority")]
    #[error("gateway OAuth requires the credential broker to be enabled")]
    GatewayBrokerDisabled,
    #[cfg(feature = "connector-authority")]
    #[error("could not prepare the public OAuth provider transport")]
    OAuthTransport(#[source] crate::provider_grants::EgressError),
    #[cfg(feature = "connector-authority")]
    #[error("native OAuth token material requires explicit OpenBao read and write child scopes")]
    MissingTokenSetChildScopes,
    #[cfg(feature = "connector-authority")]
    #[error("native stage material requires an explicit OpenBao create child scope")]
    MissingTokenSetCreateScope,
    #[cfg(feature = "connector-authority")]
    #[error("native stage material requires an explicit OpenBao destroy child scope")]
    MissingTokenSetDestroyScope,
    #[cfg(feature = "connector-authority")]
    #[error("could not authenticate the native OAuth token material adapter with OpenBao")]
    TokenSetLogin(#[source] OpenBaoLoginError),
    #[cfg(not(feature = "connector-authority"))]
    #[error("the configured Connector authority requires the connector-authority build feature")]
    ConnectorAuthorityDisabled,
}

/// Reads the operator's restore-fence authority before the service starts.
///
/// The bucket is never created here: the restore operator provisions and
/// advances it outside the broker history restore set.
pub async fn prepare(config: &ServiceConfig, sources: &ReleaseSources) -> Result<NativeBroker, BrokerStartupError> {
    #[cfg(not(feature = "connector-authority"))]
    if config.broker.connector_authorities_file.is_some() {
        return Err(BrokerStartupError::ConnectorAuthorityDisabled);
    }
    #[cfg(feature = "connector-authority")]
    let connector_authorities = config
        .broker
        .connector_authorities_file
        .as_deref()
        .map(|path| ConnectorAuthorityConfig::load(path, &trogon_std::fs::SystemFs, &trogon_std::env::SystemEnv))
        .transpose()?;
    let restore = config
        .broker
        .restore_nats
        .clone()
        .ok_or(BrokerStartupError::RestoreNotConfigured)?;
    let client = trogon_nats::connect(&restore, NATS_CONNECT_TIMEOUT)
        .await
        .map_err(BrokerStartupError::RestoreConnect)?;
    let restore_fence = RestoreFence::open(&async_nats::jetstream::new(client))
        .await
        .map_err(BrokerStartupError::RestoreFence)?;
    Ok(NativeBroker {
        stores: config.broker.stores.clone(),
        restore_fence,
        tenants: sources.tenant_owners.clone(),
        #[cfg(feature = "connector-authority")]
        connector_authorities,
    })
}

#[cfg(test)]
mod tests;
