use std::sync::Arc;
use std::time::Duration;

use trogon_secret_store::OpenBaoTokenSetMaterial;
use trogon_std::time::SystemClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, credential_resource_parent,
};
use trogonai_credential_broker_proto::v1alpha1::AcquisitionFailureReason;

use crate::XkeySealer;
use crate::broker::admission::{AdmissionLeaseState, SessionEgressContextSource};
use crate::broker::ports::{
    BrokerAdmission, CustodyAdmission, CustodyMaterial, CustodyMaterialOutcome, CustodyMaterialRequest, KeyPolicy,
};
use crate::broker::store::CustodyStore;
use crate::broker::{BrokerStores, NativeBrokerPorts};
use crate::broker_material::{
    AdmittedOAuthMaterial, AdmittedOAuthMaterialError, BrokerMaterialError, ClientAuthenticationSource,
    CustodyRefreshDispatch, OAuthRefreshManager, PinnedDiscoveryEndpoints, SecretStoreTokenSetRotation,
    StoreTokenSetCandidate, StoredOAuthMaterial, ValidityPolicy, broker_refusal,
};
use crate::broker_token_envelope::{KsmTokenSetEnvelope, TokenSetKeySeriesSource, TokenSetKsm};
use crate::provider_grants::{ProviderGrantEffects, ProviderHttp};

use super::{ConnectorAuthorities, ConnectorAuthoritiesError, ConnectorCustodyReaders};

/// Effect and custody inputs shared by the native stored-OAuth runtime.
pub struct NativeStoredOAuthInputs<S, K, A, H> {
    pub token_sets: OpenBaoTokenSetMaterial,
    pub envelope: KsmTokenSetEnvelope<S, K>,
    pub client_authentication: A,
    pub effects: ProviderGrantEffects<H>,
    pub validity: ValidityPolicy,
}

/// Provider effects and scoped KMS transport supplied by the hosting process.
pub struct NativeStoredOAuthStartupInputs<R, T, A, H> {
    pub key_transport: R,
    pub key_tokens: T,
    pub key_timeout: Duration,
    pub client_authentication: A,
    pub effects: ProviderGrantEffects<H>,
    pub validity: ValidityPolicy,
}

struct NativeStoredOAuthMaterial<S, K, A, H, P> {
    manager: OAuthRefreshManager,
    readers: ConnectorCustodyReaders,
    custody: CustodyStore,
    key_policy: Arc<P>,
    reply_sealer: XkeySealer,
    inputs: NativeStoredOAuthInputs<S, K, Arc<A>, H>,
}

impl ConnectorAuthorities {
    /// Builds stored-OAuth material and publication policy from the same live authorities.
    pub fn into_stored_oauth_ports<E, S, K, A, H>(
        self,
        stores: BrokerStores,
        sessions: E,
        inputs: NativeStoredOAuthInputs<S, K, A, H>,
        reply_sealer: XkeySealer,
    ) -> Result<
        NativeBrokerPorts<
            impl BrokerAdmission<Lease = AdmissionLeaseState>,
            impl CustodyAdmission,
            impl CustodyMaterial,
            impl KeyPolicy,
        >,
        ConnectorAuthoritiesError,
    >
    where
        E: SessionEgressContextSource,
        S: TokenSetKeySeriesSource + Clone,
        K: TokenSetKsm + Clone,
        A: ClientAuthenticationSource,
        H: ProviderHttp + Clone,
    {
        let readers = self.custody_readers()?;
        let key_policy = Arc::new(readers.stored_oauth_key_policy(
            stores.acquisition.clone(),
            inputs.token_sets.clone(),
            inputs.envelope.clone(),
        )?);
        let material = NativeStoredOAuthMaterial {
            manager: OAuthRefreshManager::default(),
            readers,
            custody: stores.custody,
            key_policy: Arc::clone(&key_policy),
            reply_sealer,
            inputs: NativeStoredOAuthInputs {
                token_sets: inputs.token_sets,
                envelope: inputs.envelope,
                client_authentication: Arc::new(inputs.client_authentication),
                effects: inputs.effects,
                validity: inputs.validity,
            },
        };
        self.into_configured_native_ports(stores.acquisition, sessions, material, key_policy)
    }
}

impl<S, K, A, H, P> CustodyMaterial for NativeStoredOAuthMaterial<S, K, A, H, P>
where
    S: TokenSetKeySeriesSource + Clone,
    K: TokenSetKsm + Clone,
    A: ClientAuthenticationSource,
    H: ProviderHttp + Clone,
    P: KeyPolicy,
{
    type Error = AdmittedOAuthMaterialError;

    fn refusal(&self, error: &Self::Error) -> Option<AcquisitionFailureReason> {
        match error {
            AdmittedOAuthMaterialError::Material(error) => broker_refusal(error),
            AdmittedOAuthMaterialError::RefreshOutcomeUnknown => None,
        }
    }

    async fn acquire(&self, request: CustodyMaterialRequest) -> Result<CustodyMaterialOutcome, Self::Error> {
        let parent = request
            .acceptance
            .connection_ref
            .as_option()
            .and_then(|connection| connection.resource_parent.as_option())
            .filter(|parent| {
                parent
                    .project_id
                    .as_option()
                    .is_some_and(|project| !project.value.is_empty())
            })
            .cloned()
            .ok_or(BrokerMaterialError::Denied)?;
        let history = self
            .readers
            .credential_history(CredentialResourceParent {
                scope: Some(credential_resource_parent::Scope::Project(Box::new(parent))),
            })
            .map_err(|_| BrokerMaterialError::Unavailable)?;
        let inputs = &self.inputs;
        let read = StoredOAuthMaterial::new(
            self.readers.clone(),
            inputs.token_sets.clone(),
            Arc::clone(&self.key_policy),
            inputs.envelope.clone(),
            self.readers.clone(),
            self.reply_sealer.clone(),
            SystemClock,
            inputs.validity,
        );
        let refresh = CustodyRefreshDispatch::with_authoritative_profile(
            self.readers.clone(),
            inputs.token_sets.clone(),
            Arc::clone(&self.key_policy),
            inputs.envelope.clone(),
            inputs.envelope.clone(),
            history.clone(),
            SecretStoreTokenSetRotation::new(inputs.token_sets.clone()),
            self.readers.connections.clone(),
            self.readers.connections.clone(),
            history,
            Arc::clone(&inputs.client_authentication),
            PinnedDiscoveryEndpoints,
            inputs.effects.clone(),
            SystemClock,
            StoreTokenSetCandidate::new(inputs.token_sets.clone(), inputs.envelope.clone()),
        )
        .with_operation_writer(self.custody.clone());
        AdmittedOAuthMaterial::with_manager(read, refresh, self.manager.clone())
            .acquire(request)
            .await
    }
}
