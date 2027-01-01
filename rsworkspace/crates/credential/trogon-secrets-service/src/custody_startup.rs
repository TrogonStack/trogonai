//! Native startup composition for protected staged custody and account identity.
//!
//! [`NativeCustody`] binds the four `SecretExchangeService` stage operations and
//! the two account-identity operations on one client, then supervises both
//! servers until shutdown. It opens the protected stage history and the
//! operator-managed account-identity registry before binding either route, so
//! missing custody storage cannot leave a partially serving surface.
//!
//! Every authority is supplied by its owner. There is no permissive production
//! default:
//! - the caller-policy registry must identify the exact registered connections
//!   service for each tenant;
//! - `StageAuthority` must supply authoritative attempt, connection and claim
//!   facts;
//! - `StageMaterial` must supply the custody token-set store and trusted
//!   promotion context;
//! - `AccountIdentityAuthority` must authenticate the registered probe worker
//!   and the exact attempt/stage/correlation;
//! - `AccountIdentityKeys` must supply the custody key ring and its external
//!   monotonic recovery fence.
//!
use std::future::Future;
use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
#[cfg(feature = "connector-authority")]
use trogon_decider_nats::JetStreamStore;
use trogon_std::EpochClock;

use crate::account_identity::{
    AccountIdentityAuthority, AccountIdentityAuthorityOwner, AccountIdentityCaller, AccountIdentityKeys,
    AccountIdentityProbeSealer, AccountIdentityServer, AccountIdentityServerError, AccountIdentityService,
    AccountIdentityServiceError, AuthorityError, AuthorizedAttempt, AuthorizedProbeWorker,
    JetStreamAccountIdentityStore, JetStreamAccountIdentityStoreError,
};
#[cfg(feature = "connector-authority")]
use crate::broker_credential_history::CredentialHistorySubjects;
use crate::broker_credential_history::{
    CredentialHistoryStore, CredentialHistoryStoreConfig, CredentialHistoryStoreError,
};
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry};
use crate::stage_custody::{
    AttemptStageFacts, CommittedActivation, StageAuthority, StageCaller, StageCustodyService, StageError,
    StageMaterial, StageServer, StageServerError, StageStore,
};
use crate::{AdmissionLimit, TenantAccount};

/// The owner-supplied authorities for one native custody composition.
///
/// `caller_policy` is the live registry of the exact connections service for
/// each tenant. It is applied before both owner authorities, so a permissive
/// authority cannot accidentally admit an unregistered caller. The
/// owner-supplied [`AccountIdentityAuthority`] remains responsible for the
/// registered probe-worker xkey, which is a separate authority.
pub struct NativeCustodyPorts<A, M, I, K, X, C, R> {
    pub stage_authority: A,
    pub stage_material: M,
    pub account_identity_authority: I,
    pub account_identity_keys: K,
    pub account_identity_probe_sealer: X,
    pub account_identity_clock: C,
    pub caller_policy: R,
}

/// The protected stage and account-identity routes as one supervised unit.
pub struct NativeCustody<A, M, I, K, X, C, R> {
    stage_history: NativeStageHistory,
    ports: NativeCustodyPorts<A, M, I, K, X, C, R>,
}

enum NativeStageHistory {
    Configured(CredentialHistoryStoreConfig),
    #[cfg(feature = "connector-authority")]
    Opened(Box<StageStore<JetStreamStore<CredentialHistorySubjects>>>),
}

impl<A, M, I, K, X, C, R> NativeCustody<A, M, I, K, X, C, R> {
    pub fn new(stage_history: CredentialHistoryStoreConfig, ports: NativeCustodyPorts<A, M, I, K, X, C, R>) -> Self {
        Self {
            stage_history: NativeStageHistory::Configured(stage_history),
            ports,
        }
    }

    #[cfg(feature = "connector-authority")]
    pub(crate) fn from_stage_store(
        store: StageStore<JetStreamStore<CredentialHistorySubjects>>,
        ports: NativeCustodyPorts<A, M, I, K, X, C, R>,
    ) -> Self {
        Self {
            stage_history: NativeStageHistory::Opened(Box::new(store)),
            ports,
        }
    }
}

impl<A, M, I, K, X, C, R> NativeCustody<A, M, I, K, X, C, R>
where
    A: StageAuthority + 'static,
    M: StageMaterial + 'static,
    I: AccountIdentityAuthority + 'static,
    K: AccountIdentityKeys + 'static,
    X: AccountIdentityProbeSealer + 'static,
    C: EpochClock + 'static,
    R: CapsuleServiceRegistry + 'static,
{
    #[cfg(feature = "connector-authority")]
    pub(crate) fn exchange_stage(
        &self,
    ) -> Option<impl crate::stage_custody::material_adapter::StageMetadata + use<A, M, I, K, X, C, R>>
    where
        A: Clone,
        M: Clone,
        R: Clone,
    {
        let NativeStageHistory::Opened(store) = &self.stage_history else {
            return None;
        };
        let callers = RegisteredCallerPolicy::new(self.ports.caller_policy.clone());
        let authority = RegisteredStageAuthority::new(self.ports.stage_authority.clone(), callers);
        Some(StageCustodyService::new(
            store.as_ref().clone(),
            authority,
            self.ports.stage_material.clone(),
        ))
    }

    /// Opens protected custody storage, binds both routes, and serves until
    /// `shutdown` or until either route stops.
    ///
    /// Cancellation during any startup await returns `Ok(())` without
    /// subscribing. If either serving route fails, its sibling is cancelled
    /// and the failure is returned.
    pub async fn serve(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
    ) -> Result<(), NativeCustodyError> {
        self.serve_with_ready(client, limit, shutdown, || {}).await
    }

    pub(crate) async fn serve_with_ready(
        self,
        client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<(), NativeCustodyError> {
        let context = jetstream::new(client.clone());
        let identity_store = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = JetStreamAccountIdentityStore::open(&context) => {
                result.map_err(NativeCustodyError::IdentityRegistry)?
            }
        };
        let stage_history = match self.stage_history {
            NativeStageHistory::Configured(config) => tokio::select! {
                biased;
                () = shutdown.cancelled() => return Ok(()),
                result = Box::pin(CredentialHistoryStore::open(context.clone(), config)) => {
                    StageStore::new(result.map_err(NativeCustodyError::StageHistory)?)
                }
            },
            #[cfg(feature = "connector-authority")]
            NativeStageHistory::Opened(store) => *store,
        };

        let callers = RegisteredCallerPolicy::new(self.ports.caller_policy);
        let stage_authority = RegisteredStageAuthority::new(self.ports.stage_authority, callers.clone());
        let stage_service = StageCustodyService::new(stage_history, stage_authority, self.ports.stage_material);
        let stage = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = StageServer::bind(client.clone(), stage_service, limit) => {
                result.map_err(NativeCustodyError::Stage)?
            }
        };

        let identity_authority =
            RegisteredAccountIdentityAuthority::new(self.ports.account_identity_authority, callers);
        let identity_service = AccountIdentityService::new(
            identity_store,
            identity_authority,
            self.ports.account_identity_keys,
            self.ports.account_identity_probe_sealer,
            self.ports.account_identity_clock,
        )
        .map_err(NativeCustodyError::IdentityService)?;
        let identity = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = AccountIdentityServer::bind(client, identity_service, limit) => {
                result.map_err(NativeCustodyError::AccountIdentity)?
            }
        };

        tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = confirm_ready(&context, ready) => result?,
        }
        let (stage, identity) = until_either_stops(&shutdown, |stop| stage.run(stop), |stop| identity.run(stop)).await;
        match (stage, identity) {
            (Err(error), _) => Err(NativeCustodyError::Stage(error)),
            (Ok(()), Err(error)) => Err(NativeCustodyError::AccountIdentity(error)),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

async fn confirm_ready(context: &jetstream::Context, ready: impl FnOnce()) -> Result<(), NativeCustodyError> {
    // A client flush drains local writes. A reply on the same connection also
    // orders readiness after the server has processed both sets of subscriptions.
    // Recheck the existing registry so this requires no new NATS permissions.
    JetStreamAccountIdentityStore::open(context).await?;
    ready();
    Ok(())
}

/// The live registry policy for the tenant's registered connections service.
///
/// The registry is shared by both protected route families. A registry miss is
/// a denial; an unavailable registry is an explicit failure.
pub struct RegisteredCallerPolicy<R> {
    registry: Arc<R>,
}

impl<R> RegisteredCallerPolicy<R> {
    pub fn new(registry: R) -> Self {
        Self {
            registry: Arc::new(registry),
        }
    }
}

impl<R> Clone for RegisteredCallerPolicy<R> {
    fn clone(&self) -> Self {
        Self {
            registry: Arc::clone(&self.registry),
        }
    }
}

impl<R> RegisteredCallerPolicy<R>
where
    R: CapsuleServiceRegistry,
{
    /// Admits only the exact connections service registered for `tenant`.
    pub async fn admit_service(
        &self,
        tenant: TenantAccount,
        service: RuntimeServiceId,
    ) -> Result<(), CallerPolicyError> {
        let registered = self
            .registry
            .connections_service(&tenant)
            .await
            .map_err(CallerPolicyError::from)?;
        if registered.service() == &service {
            Ok(())
        } else {
            Err(CallerPolicyError::Denied)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CallerPolicyError {
    #[error("the caller is not the registered connections service")]
    Denied,
    #[error("the registered connections service registry is unavailable")]
    Unavailable,
}

impl From<CapsuleRegistryError> for CallerPolicyError {
    fn from(error: CapsuleRegistryError) -> Self {
        match error {
            CapsuleRegistryError::NotFound => Self::Denied,
            CapsuleRegistryError::Unavailable => Self::Unavailable,
        }
    }
}

/// Applies the registered connections-service policy before the owner's
/// [`StageAuthority`].
pub struct RegisteredStageAuthority<A, R> {
    inner: A,
    callers: RegisteredCallerPolicy<R>,
}

impl<A, R> RegisteredStageAuthority<A, R> {
    pub fn new(inner: A, callers: RegisteredCallerPolicy<R>) -> Self {
        Self { inner, callers }
    }
}

impl<A, R> StageAuthority for RegisteredStageAuthority<A, R>
where
    A: StageAuthority,
    R: CapsuleServiceRegistry,
{
    async fn admit(
        &self,
        caller: &StageCaller,
        attempt_ref: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuthorizationAttemptRef,
    ) -> Result<AttemptStageFacts, StageError> {
        self.callers
            .admit_service(caller.tenant().clone(), caller.service().clone())
            .await
            .map_err(stage_policy_error)?;
        self.inner.admit(caller, attempt_ref).await
    }

    async fn activation(
        &self,
        protection: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::StagePromotionProtection,
    ) -> Result<Option<CommittedActivation>, StageError> {
        self.inner.activation(protection).await
    }
}

fn stage_policy_error(error: CallerPolicyError) -> StageError {
    match error {
        CallerPolicyError::Denied => StageError::Denied,
        CallerPolicyError::Unavailable => {
            StageError::Unavailable("the registered connections service registry is unavailable".to_owned())
        }
    }
}

/// Applies the registered connections-service policy to receipt reads and
/// delegates probe admission to the owner authority that holds the
/// probe-worker registry.
pub struct RegisteredAccountIdentityAuthority<A, R> {
    inner: A,
    callers: RegisteredCallerPolicy<R>,
}

impl<A, R> RegisteredAccountIdentityAuthority<A, R> {
    pub fn new(inner: A, callers: RegisteredCallerPolicy<R>) -> Self {
        Self { inner, callers }
    }
}

impl<A, R> AccountIdentityAuthority for RegisteredAccountIdentityAuthority<A, R>
where
    A: AccountIdentityAuthority,
    R: CapsuleServiceRegistry,
{
    async fn admit_connections(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &trogonai_secrets_exchange_proto::v1alpha1::AttemptRef,
        correlation_id: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        self.callers
            .admit_service(caller.tenant().clone(), caller.service().clone())
            .await
            .map_err(identity_policy_error)?;
        self.inner.admit_connections(caller, attempt, correlation_id).await
    }

    async fn admit_probe(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &trogonai_secrets_exchange_proto::v1alpha1::AttemptRef,
        correlation_id: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        self.inner.admit_probe(caller, attempt, correlation_id).await
    }
}

fn identity_policy_error(error: CallerPolicyError) -> AuthorityError {
    match error {
        CallerPolicyError::Denied => AuthorityError::Denied,
        CallerPolicyError::Unavailable => {
            AuthorityError::Unavailable(AccountIdentityAuthorityOwner::ConnectionsServiceRegistry)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NativeCustodyError {
    #[error("account identity registry could not be opened")]
    IdentityRegistry(#[from] JetStreamAccountIdentityStoreError),
    #[error("staged credential history could not be opened")]
    StageHistory(#[from] CredentialHistoryStoreError),
    #[error("account identity service could not be initialized")]
    IdentityService(#[from] AccountIdentityServiceError),
    #[error("staged custody route could not start or stopped serving")]
    Stage(#[from] StageServerError),
    #[error("account identity route could not start or stopped serving")]
    AccountIdentity(#[from] AccountIdentityServerError),
}

async fn until_either_stops<A, B>(
    shutdown: &CancellationToken,
    first: impl FnOnce(CancellationToken) -> A,
    second: impl FnOnce(CancellationToken) -> B,
) -> (A::Output, B::Output)
where
    A: Future,
    B: Future,
{
    let stopping = shutdown.child_token();
    let first = first(stopping.clone());
    let second = second(stopping.clone());
    tokio::join!(
        async {
            let output = first.await;
            stopping.cancel();
            output
        },
        async {
            let output = second.await;
            stopping.cancel();
            output
        },
    )
}

#[cfg(test)]
mod tests;
