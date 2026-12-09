//! Production composition of custody grant dispatch.
//!
//! [`CustodyRefreshDispatch`] wires the write-ahead coordinator to the
//! authoritative `secrets/credentials` history twice: as the binding source's
//! single-flight check and as the durable `RefreshJournal`. The same history
//! is the only recovery journal. Provider effects stay behind
//! `ProviderGrantEffects`, and recovery never constructs one.
//!
//! [`AdmittedOAuthMaterial`] is the production `CustodyMaterial` for a stored
//! OAuth grant. It keeps the read-only adapter free of side effects: a
//! `RefreshRequired` read runs the write-ahead refresh and then re-reads the
//! committed generation. [`ClientCredentialsMaterial`] dispatches the
//! reviewed client-credentials grant. User-exchange and installation profiles
//! have no complete reviewed runtime contract in this checkout and stay
//! fail-closed.

use std::future::Future;

use trogon_secret_store::SecretStoreTokenSetGet;
use trogon_std::time::EpochClock;
use trogonai_proto::connections::types::v1alpha1::GrantedAuthority;
use trogonai_proto::secrets::broker::custody::v1alpha1::{CredentialRefreshRef, CustodyOperationRef};
use trogonai_proto::secrets::credentials::v1alpha1::RefreshTrigger;

use crate::broker::ports::{
    CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, CustodyOperationWriter, KeyPolicy,
};
use crate::provider_grants::{
    ClientCredentialsRequest, ProviderGrantEffects, ProviderGrantError, ProviderHttp, ProviderOperation,
    ProviderRefusal, ProviderTokens, VerifiedWriteAheadIntent,
};

use super::history::{AuthoritativeCredentialHistory, HistoryCheckedBindings};
use super::read::{broker_refusal, key_policy_request, recheck, seal_access_outcome, validate_request};
use super::recovery::{
    CredentialHistoryRecovery, RecoveryError, RecoveryJournal, RecoveryOutcome, RecoveryRequest,
    TokenSetCandidateSource,
};
use super::refresh_profile::AuthoritativeRefreshProfile;
use super::{
    BrokerMaterialError, CredentialBindingSource, NoRefreshLink, PreDispatchRefusal, RefreshCoordinator,
    RefreshDispatchLink, RefreshJournal, RefreshProfileError, RefreshProfileSource, RefreshRequest, RefreshSettlement,
    RefreshTokenSetSealer, TokenSetOpener, TokenSetRotationStore, TokenSetValidity, ValidityPolicy,
};

type HistoryCheckedRefresh<B, S, K, O, T, J, W, P, H, C, L> =
    RefreshCoordinator<HistoryCheckedBindings<B, J>, S, K, O, T, J, W, P, H, C, L>;

/// The custody refresh transaction and its no-redispatch recovery path.
pub struct CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, L = NoRefreshLink> {
    coordinator: HistoryCheckedRefresh<B, S, K, O, T, J, W, P, H, C, L>,
    recovery: CredentialHistoryRecovery<J, R>,
}

impl<B, S, K, O, T, J, W, P, H, C, R> CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, NoRefreshLink> {
    /// Wires the production transaction. `history` is both the authoritative
    /// binding check and the write-ahead journal; `candidates` is the durable
    /// token-set store used only by recovery.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        bindings: B,
        store: S,
        key_policy: K,
        opener: O,
        sealer: T,
        history: J,
        rotations: W,
        profiles: P,
        effects: ProviderGrantEffects<H>,
        clock: C,
        candidates: R,
    ) -> Self
    where
        J: Clone,
    {
        let coordinator = RefreshCoordinator::new(
            HistoryCheckedBindings::new(bindings, history.clone()),
            store,
            key_policy,
            opener,
            sealer,
            history.clone(),
            rotations,
            profiles,
            effects,
            clock,
        );
        let recovery = CredentialHistoryRecovery::new(history, candidates);
        Self { coordinator, recovery }
    }
}

impl<B, S, K, O, T, J, W, P, H, C, R> CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, NoRefreshLink> {
    /// Links each refresh into the custody operation before its durable
    /// credential-stream dispatch.
    pub fn with_operation_writer<Writer>(
        self,
        writer: Writer,
    ) -> LinkedCustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, Writer>
    where
        Writer: CustodyOperationWriter,
    {
        CustodyRefreshDispatch {
            coordinator: self.coordinator.with_link(CustodyRefreshLink::new(writer)),
            recovery: self.recovery,
        }
    }
}

/// Adapts the custody operation writer into the coordinator's refresh link.
pub struct CustodyRefreshLink<W> {
    writer: W,
}

/// A custody refresh dispatch whose refresh is linked into the custody
/// operation before the credential-stream write-ahead append.
pub type LinkedCustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, Writer> =
    CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, CustodyRefreshLink<Writer>>;

impl<W> CustodyRefreshLink<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }
}

impl<W> RefreshDispatchLink for CustodyRefreshLink<W>
where
    W: CustodyOperationWriter,
{
    async fn link(&self, operation: &CustodyOperationRef, refresh: CredentialRefreshRef) -> Result<(), ()> {
        if refresh.resource_parent.as_option().is_none()
            || refresh.secret_ref.as_option().is_none()
            || refresh.refresh_operation_id.as_option().is_none()
        {
            return Err(());
        }
        self.writer.link_refresh(operation, refresh).await.map_err(|_| ())
    }
}

impl<B, S, K, O, T, J, W, H, C, R, CH, A, CR, M, D>
    CustodyRefreshDispatch<B, S, K, O, T, J, W, AuthoritativeRefreshProfile<CH, A, CR, M, D>, H, C, R>
where
    J: Clone,
{
    /// Wires the production refresh transaction to the authoritative
    /// release/app/credential profile. Provider HTTP stays inside the
    /// coordinator's private effect.
    #[allow(clippy::too_many_arguments)]
    pub fn with_authoritative_profile(
        bindings: B,
        store: S,
        key_policy: K,
        opener: O,
        sealer: T,
        history: J,
        rotations: W,
        connections: CH,
        apps: A,
        credentials: CR,
        client_authentication: M,
        discovered_endpoints: D,
        effects: ProviderGrantEffects<H>,
        clock: C,
        candidates: R,
    ) -> Self {
        Self::new(
            bindings,
            store,
            key_policy,
            opener,
            sealer,
            history,
            rotations,
            AuthoritativeRefreshProfile::new(
                connections,
                apps,
                credentials,
                client_authentication,
                discovered_endpoints,
            ),
            effects,
            clock,
            candidates,
        )
    }
}

impl<B, S, K, O, T, J, W, P, H, C, R, L> CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, L>
where
    B: CredentialBindingSource,
    S: SecretStoreTokenSetGet,
    K: KeyPolicy,
    O: TokenSetOpener,
    T: RefreshTokenSetSealer,
    J: AuthoritativeCredentialHistory + RefreshJournal + RecoveryJournal + Clone,
    W: TokenSetRotationStore,
    P: RefreshProfileSource,
    H: ProviderHttp,
    C: EpochClock,
    R: TokenSetCandidateSource,
    L: RefreshDispatchLink,
{
    /// Runs one ordinary refresh. The coordinator refuses an unsettled
    /// operation before any provider call, so a retry cannot redispatch it.
    pub async fn refresh(&self, request: RefreshRequest) -> Result<RefreshSettlement, BrokerMaterialError> {
        self.coordinator.refresh(request).await
    }

    /// Settles an uncertain refresh from the durable candidate only.
    pub async fn recover(
        &self,
        request: RecoveryRequest,
        authority: GrantedAuthority,
    ) -> Result<RecoveryOutcome, RecoveryError> {
        self.recovery.recover(request, authority).await
    }
}

#[cfg(test)]
#[path = "tests/dispatch_tests.rs"]
mod dispatch_tests;

/// The refresh operation an admitted read may trigger.
pub trait RefreshRunner: Send + Sync {
    fn refresh(
        &self,
        request: RefreshRequest,
    ) -> impl Future<Output = Result<RefreshSettlement, BrokerMaterialError>> + Send;
}

impl<B, S, K, O, T, J, W, P, H, C, R, L> RefreshRunner for CustodyRefreshDispatch<B, S, K, O, T, J, W, P, H, C, R, L>
where
    B: CredentialBindingSource,
    S: SecretStoreTokenSetGet,
    K: KeyPolicy,
    O: TokenSetOpener,
    T: RefreshTokenSetSealer,
    J: AuthoritativeCredentialHistory + RefreshJournal + RecoveryJournal + Clone,
    W: TokenSetRotationStore,
    P: RefreshProfileSource,
    H: ProviderHttp,
    C: EpochClock,
    R: TokenSetCandidateSource,
    L: RefreshDispatchLink,
{
    async fn refresh(&self, request: RefreshRequest) -> Result<RefreshSettlement, BrokerMaterialError> {
        CustodyRefreshDispatch::refresh(self, request).await
    }
}

/// Production stored-OAuth custody material.
///
/// The read adapter stays read-only. When it reports `RefreshRequired`, this
/// adapter runs the existing write-ahead refresh and then re-reads the exact
/// committed generation before emitting any material.
pub struct AdmittedOAuthMaterial<M, R> {
    read: M,
    refresh: R,
}

impl<M, R> AdmittedOAuthMaterial<M, R> {
    pub fn new(read: M, refresh: R) -> Self {
        Self { read, refresh }
    }
}

/// Why admitted stored-OAuth material could not be produced.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AdmittedOAuthMaterialError {
    #[error(transparent)]
    Material(#[from] BrokerMaterialError),
    /// The refresh may have reached the provider. Custody must keep the
    /// operation unsettled rather than record a definitive failure.
    #[error("the refresh outcome is unknown")]
    RefreshOutcomeUnknown,
}

impl<M, R> CustodyMaterial for AdmittedOAuthMaterial<M, R>
where
    M: CustodyMaterial<Error = BrokerMaterialError>,
    R: RefreshRunner,
{
    type Error = AdmittedOAuthMaterialError;

    fn refusal(
        &self,
        error: &Self::Error,
    ) -> Option<trogonai_proto::secrets::broker::v1alpha1::AcquisitionFailureReason> {
        match error {
            AdmittedOAuthMaterialError::RefreshOutcomeUnknown => None,
            AdmittedOAuthMaterialError::Material(error) => self.read.refusal(error),
        }
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        match self.read.acquire(request.clone()).await {
            Err(BrokerMaterialError::RefreshRequired) => {}
            Err(error) => return Err(error.into()),
            Ok(outcome) => return Ok(outcome),
        }

        let settlement = self
            .refresh
            .refresh(RefreshRequest {
                material: request.clone(),
                trigger: RefreshTrigger::OnDemand,
            })
            .await?;
        let new_generation = match settlement {
            RefreshSettlement::Committed { bundle_generation, .. } => bundle_generation,
            RefreshSettlement::NotDispatched { reason } => {
                return Err(pre_dispatch_error(reason).into());
            }
            RefreshSettlement::OutcomeUnknown { .. } => {
                return Err(AdmittedOAuthMaterialError::RefreshOutcomeUnknown);
            }
            RefreshSettlement::InvalidGrant { .. } | RefreshSettlement::AuthorityWidened { .. } => {
                return Err(BrokerMaterialError::ReconnectRequired.into());
            }
            RefreshSettlement::Rejected { reason, .. } => {
                let error = match reason {
                    trogonai_proto::secrets::credentials::v1alpha1::RefreshRejectionReason::ProviderRateLimited
                    | trogonai_proto::secrets::credentials::v1alpha1::RefreshRejectionReason::ProviderUnreachable => {
                        BrokerMaterialError::Unavailable
                    }
                    _ => BrokerMaterialError::Denied,
                };
                return Err(error.into());
            }
        };

        let mut reread = request;
        reread.credential_generation = new_generation;
        match self.read.acquire(reread).await {
            Err(BrokerMaterialError::RefreshRequired) => Err(BrokerMaterialError::RefreshRequired.into()),
            Err(error) => Err(error.into()),
            Ok(outcome) => Ok(outcome),
        }
    }
}

fn pre_dispatch_error(reason: PreDispatchRefusal) -> BrokerMaterialError {
    match reason {
        PreDispatchRefusal::Denied | PreDispatchRefusal::InvalidProfile => BrokerMaterialError::Denied,
        PreDispatchRefusal::Unavailable => BrokerMaterialError::Unavailable,
        PreDispatchRefusal::KeyDenied => BrokerMaterialError::KeyDenied,
        PreDispatchRefusal::ReconnectRequired
        | PreDispatchRefusal::NoRefreshCredential
        | PreDispatchRefusal::RefreshTokenExpired => BrokerMaterialError::ReconnectRequired,
        PreDispatchRefusal::RefreshPending => BrokerMaterialError::RefreshPending,
        PreDispatchRefusal::StaleGeneration => BrokerMaterialError::StaleGeneration,
        PreDispatchRefusal::IntegrityFailure => BrokerMaterialError::IntegrityFailure,
        PreDispatchRefusal::MalformedMaterial => BrokerMaterialError::MalformedMaterial,
    }
}

fn profile_error(error: RefreshProfileError) -> BrokerMaterialError {
    match error {
        RefreshProfileError::Denied | RefreshProfileError::Invalid => BrokerMaterialError::Denied,
        RefreshProfileError::Unavailable => BrokerMaterialError::Unavailable,
    }
}

fn provider_error(error: ProviderGrantError) -> BrokerMaterialError {
    match error {
        ProviderGrantError::Refused(ProviderRefusal::RateLimited { .. })
        | ProviderGrantError::Unreachable(_)
        | ProviderGrantError::OutcomeUnknown(_) => BrokerMaterialError::Unavailable,
        _ => BrokerMaterialError::Denied,
    }
}

/// Resolves and dispatches a reviewed client-credentials grant. The provider
/// HTTP effect is private to this type.
pub struct ClientCredentialsDispatch<P, H> {
    profiles: P,
    effects: ProviderGrantEffects<H>,
}

impl<P, H> ClientCredentialsDispatch<P, H> {
    pub fn new(profiles: P, effects: ProviderGrantEffects<H>) -> Self {
        Self { profiles, effects }
    }
}

impl<P, H> ClientCredentialsDispatch<P, H>
where
    P: super::refresh_profile::ClientCredentialsProfileSource,
    H: ProviderHttp,
{
    pub async fn dispatch(&self, request: &CustodyMaterialRequest) -> Result<ProviderTokens, BrokerMaterialError> {
        let profile = self.profiles.profile(request).await.map_err(profile_error)?;
        let intent = VerifiedWriteAheadIntent::from_custody(
            profile.operation_id.value.clone(),
            ProviderOperation::ClientCredentials,
        );
        self.effects
            .client_credentials(ClientCredentialsRequest {
                intent,
                token_endpoint: profile.token_endpoint,
                client_authentication: profile.client_authentication,
                scope: profile.scope,
                resources: profile.resources,
                audiences: profile.audiences,
                fixed_parameters: profile.fixed_parameters,
                response: profile.response,
            })
            .await
            .map_err(provider_error)
    }
}

/// Production `CustodyMaterial` for the reviewed client-credentials grant.
pub struct ClientCredentialsMaterial<P, H, R, Q, K, C> {
    dispatch: ClientCredentialsDispatch<P, H>,
    recipients: R,
    sealer: Q,
    key_policy: K,
    clock: C,
    validity: ValidityPolicy,
}

impl<P, H, R, Q, K, C> ClientCredentialsMaterial<P, H, R, Q, K, C> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        profiles: P,
        effects: ProviderGrantEffects<H>,
        recipients: R,
        sealer: Q,
        key_policy: K,
        clock: C,
        validity: ValidityPolicy,
    ) -> Self {
        Self {
            dispatch: ClientCredentialsDispatch::new(profiles, effects),
            recipients,
            sealer,
            key_policy,
            clock,
            validity,
        }
    }
}

impl<P, H, R, Q, K, C> CustodyMaterial for ClientCredentialsMaterial<P, H, R, Q, K, C>
where
    P: super::refresh_profile::ClientCredentialsProfileSource,
    H: ProviderHttp,
    R: super::RecipientKeySource,
    Q: super::ReplySealer,
    K: KeyPolicy,
    C: EpochClock,
{
    type Error = BrokerMaterialError;

    fn refusal(
        &self,
        error: &Self::Error,
    ) -> Option<trogonai_proto::secrets::broker::v1alpha1::AcquisitionFailureReason> {
        broker_refusal(error)
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        validate_request(&request)?;
        let key_request = key_policy_request(&request)?;
        recheck(&self.key_policy, &key_request).await?;
        let tokens = self.dispatch.dispatch(&request).await?;
        recheck(&self.key_policy, &key_request).await?;
        let now = self.clock.system_time();
        let valid_until = match TokenSetValidity::until(&tokens.access_expiry, now, self.validity) {
            Ok(valid_until) => valid_until,
            Err(BrokerMaterialError::RefreshRequired) => return Err(BrokerMaterialError::Unavailable),
            Err(error) => return Err(error),
        };
        seal_access_outcome(
            &self.recipients,
            &self.sealer,
            &self.key_policy,
            &key_request,
            &request,
            trogonai_proto::secrets::broker::v1alpha1::credential_reply::Credential::AccessCredential(
                tokens.access_token.as_str().as_bytes().to_vec(),
            ),
            tokens.access_expiry,
            valid_until,
            request.credential_generation,
        )
        .await
    }
}
