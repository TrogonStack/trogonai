use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream;

use crate::capsule::{CapsuleAdmission, CapsuleCaller, CapsuleCustody, JetStreamCapsuleStore};
use crate::{AdmissionLimit, RequesterXkey, XkeySealer};

use super::{
    AuthorizationCodeAdmission, AuthorizationCodeCustody, AuthorizationCodeEffect, AuthorizationCodeExchangeServer,
    AuthorizationCodeExchangeServerError, AuthorizationCodeStage, CapsuleCustodyConsumer, ExchangeStateBinder,
    JetStreamExchangeJournalStore, JetStreamExchangeJournalStoreError, SealedAuthorizationCodeOpener,
    SealedVerifierOpener, StoreExchangeJournal,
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
