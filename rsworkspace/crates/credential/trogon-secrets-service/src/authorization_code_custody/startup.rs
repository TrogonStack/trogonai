use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream;
#[cfg(feature = "connector-authority")]
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectResourceParent;

#[cfg(feature = "connector-authority")]
use crate::TenantAccount;
use crate::capsule::{CapsuleAdmission, CapsuleCaller, CapsuleCustody, JetStreamCapsuleStore};
#[cfg(feature = "connector-authority")]
use crate::oauth_state::OAuthStateKeyRingAdapter;
use crate::{AdmissionLimit, RequesterXkey, XkeySealer};

use super::{
    AuthorizationCodeAdmission, AuthorizationCodeCustody, AuthorizationCodeEffect, AuthorizationCodeExchangeServer,
    AuthorizationCodeExchangeServerError, AuthorizationCodeStage, CapsuleCustodyConsumer, ExchangeStateBinder,
    JetStreamExchangeJournalStore, JetStreamExchangeJournalStoreError, SealedAuthorizationCodeOpener,
    SealedVerifierOpener, StoreExchangeJournal,
};
#[cfg(feature = "connector-authority")]
use super::{
    AuthorizationCodeAdmissionVerifier, ConnectorAuthorizationAttemptSource, OAuthExchangeStateBinder,
    RegisteredExchangeCallers,
};

/// Authorities supplied by the deployment for one authorization-code route.
pub struct NativeCodeExchange<A, O, V, B, E, S> {
    pub admission: A,
    pub code_opener: O,
    pub verifier_opener: V,
    pub state_binder: B,
    pub effects: E,
    pub stage: S,
    pub capsule_broker: CapsuleCaller,
    pub capsule_reply_key: RequesterXkey,
}

/// The native exchange shape produced by the Connector startup bridge.
#[cfg(feature = "connector-authority")]
pub type ConnectorNativeCodeExchange<R, A, P, C, O, V, E, S> = NativeCodeExchange<
    AuthorizationCodeAdmissionVerifier<RegisteredExchangeCallers<R>, ConnectorAuthorizationAttemptSource<A>, P, C>,
    O,
    V,
    OAuthExchangeStateBinder,
    E,
    S,
>;

/// Composes the native authorization-code exchange from Connector-owned
/// authorities.
///
/// The exchange endpoint reads the exact attempt through
/// [`ConnectorAuthorizationAttemptSource::for_exchange`] and verifies the
/// callback state with [`OAuthExchangeStateBinder`]. The caller still supplies
/// the reviewed profile source, provider effect, capsule keys, and stage
/// dispatcher because those authorities belong to their own composition
/// boundaries. In particular, this function has no fixture or permissive
/// fallback.
#[cfg(feature = "connector-authority")]
#[allow(clippy::too_many_arguments)]
#[allow(clippy::type_complexity)]
pub fn connector_native_code_exchange<R, A, P, C, O, V, E, S>(
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    callers: R,
    attempts: A,
    profiles: P,
    clock: C,
    code_opener: O,
    verifier_opener: V,
    state_ring: OAuthStateKeyRingAdapter,
    effects: E,
    stage: S,
    capsule_broker: CapsuleCaller,
    capsule_reply_key: RequesterXkey,
) -> ConnectorNativeCodeExchange<R, A, P, C, O, V, E, S> {
    let admission = AuthorizationCodeAdmissionVerifier::new(
        RegisteredExchangeCallers::new(callers),
        ConnectorAuthorizationAttemptSource::for_exchange(tenant.clone(), parent, attempts),
        profiles,
        clock,
    );
    NativeCodeExchange {
        admission,
        code_opener,
        verifier_opener,
        state_binder: OAuthExchangeStateBinder::new(tenant, state_ring),
        effects,
        stage,
        capsule_broker,
        capsule_reply_key,
    }
}

impl<A, O, V, B, E, S> NativeCodeExchange<A, O, V, B, E, S>
where
    A: AuthorizationCodeAdmission + 'static,
    O: SealedAuthorizationCodeOpener + 'static,
    V: SealedVerifierOpener + 'static,
    B: ExchangeStateBinder + 'static,
    E: AuthorizationCodeEffect + 'static,
    S: AuthorizationCodeStage + 'static,
{
    /// Opens the protected journal before subscribing. The capsule server
    /// must supply its own shared custody handle.
    #[allow(clippy::type_complexity)]
    pub async fn bind<CA, K>(
        self,
        client: Client,
        capsules: Arc<CapsuleCustody<JetStreamCapsuleStore, CA, XkeySealer, K>>,
        limit: AdmissionLimit,
    ) -> Result<
        AuthorizationCodeExchangeServer<
            A,
            StoreExchangeJournal<JetStreamExchangeJournalStore>,
            CapsuleCustodyConsumer<JetStreamCapsuleStore, CA, XkeySealer, K>,
            O,
            V,
            B,
            E,
            S,
        >,
        NativeCodeExchangeError,
    >
    where
        CA: CapsuleAdmission,
        K: trogon_std::EpochClock + 'static,
    {
        let context = jetstream::new(client.clone());
        let journal = StoreExchangeJournal::new(JetStreamExchangeJournalStore::open(&context).await?);
        let consumer = CapsuleCustodyConsumer::new(capsules, self.capsule_broker, self.capsule_reply_key);
        let custody = AuthorizationCodeCustody::new(
            self.admission,
            journal,
            consumer,
            self.code_opener,
            self.verifier_opener,
            self.state_binder,
            self.effects,
            self.stage,
        );
        Ok(AuthorizationCodeExchangeServer::bind(client, custody, limit).await?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NativeCodeExchangeError {
    #[error("the authorization-code exchange journal could not be opened")]
    Journal(#[from] JetStreamExchangeJournalStoreError),
    #[error("the authorization-code exchange route could not start or stopped serving")]
    Route(#[from] AuthorizationCodeExchangeServerError),
}
