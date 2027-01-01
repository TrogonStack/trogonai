use buffa::MessageField;
use trogon_credential_domain::AuditCorrelationId;
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet, TokenSetRef};
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::state::v1alpha1::acquisition::Phase;

use crate::broker::acquisition::read_acquisition;
use crate::broker::ports::{CustodyMaterialRequest, KeyPolicy, KeyPolicyDecision, KeyPolicyRequest};
use crate::broker::store::{AcquisitionStore, acquisition_stream_id};
use crate::broker_material::{
    BindingError, DurableRefreshDispatch, KeyPolicyError, TokenSetOpenError, decode_stored_token_set,
};
use crate::broker_token_envelope::{KsmTokenSetEnvelope, TokenSetKeySeriesSource};

use super::{ConnectorCustodyReaders, ConnectorOAuthBindings};

type RefreshSender<'a> = (&'a DurableRefreshDispatch, &'a TokenSetRef);

struct StoredOAuthKeyPolicy<S, K, T> {
    acquisitions: AcquisitionStore,
    bindings: ConnectorOAuthBindings,
    token_sets: T,
    envelope: KsmTokenSetEnvelope<S, K>,
}

impl ConnectorCustodyReaders {
    /// Builds a policy that reads the committed token-set version and checks its exact wrapping keys.
    pub fn stored_oauth_key_policy<S, K, T>(
        &self,
        acquisitions: AcquisitionStore,
        token_sets: T,
        envelope: KsmTokenSetEnvelope<S, K>,
    ) -> Result<impl KeyPolicy + use<S, K, T>, KeyPolicyError>
    where
        S: TokenSetKeySeriesSource,
        K: Send + Sync,
        T: SecretStoreTokenSetGet,
    {
        Ok(StoredOAuthKeyPolicy {
            acquisitions,
            bindings: self.oauth_bindings().map_err(|_| KeyPolicyError::Unavailable)?,
            token_sets,
            envelope,
        })
    }
}

impl<S, K, T> KeyPolicy for StoredOAuthKeyPolicy<S, K, T>
where
    S: TokenSetKeySeriesSource,
    K: Send + Sync,
    T: SecretStoreTokenSetGet,
{
    type Error = KeyPolicyError;

    async fn recheck(&self, request: KeyPolicyRequest) -> Result<KeyPolicyDecision, Self::Error> {
        self.check(request, None).await
    }

    async fn recheck_refresh_sender(
        &self,
        request: KeyPolicyRequest,
        dispatch: &DurableRefreshDispatch,
        original: &TokenSetRef,
    ) -> Result<KeyPolicyDecision, Self::Error> {
        self.check(request, Some((dispatch, original))).await
    }
}

impl<S, K, T> StoredOAuthKeyPolicy<S, K, T>
where
    S: TokenSetKeySeriesSource,
    K: Send + Sync,
    T: SecretStoreTokenSetGet,
{
    async fn check(
        &self,
        request: KeyPolicyRequest,
        sender: Option<RefreshSender<'_>>,
    ) -> Result<KeyPolicyDecision, KeyPolicyError> {
        let Some(material) = self.committed_material(request, sender.is_some()).await? else {
            return Ok(KeyPolicyDecision::Denied);
        };
        let selected = match self.bindings.select_for_key_policy(&material, sender).await {
            Ok(selected) => selected,
            Err(error) => return binding_refusal(error),
        };
        let correlation =
            AuditCorrelationId::new(&material.correlation_id.value).map_err(|_| KeyPolicyError::Unavailable)?;
        let sealed = self
            .token_sets
            .get_token_set(&selected.store_ref, &correlation)
            .await
            .map_err(|_| KeyPolicyError::Unavailable)?;
        let SecretMaterial::Plaintext(sealed) = sealed else {
            return Ok(KeyPolicyDecision::Denied);
        };
        let sealed = decode_stored_token_set(&sealed).map_err(|_| KeyPolicyError::Unavailable)?;
        match self
            .envelope
            .recheck_stored_keys(&sealed, &selected.seal_binding, &material.correlation_id)
            .await
        {
            Ok(()) => {}
            Err(TokenSetOpenError::KeyDenied) => return Ok(KeyPolicyDecision::Denied),
            Err(_) => return Err(KeyPolicyError::Unavailable),
        }
        let current = match self.bindings.select_for_key_policy(&material, sender).await {
            Ok(current) => current,
            Err(error) => return binding_refusal(error),
        };
        if current.store_ref != selected.store_ref || current.binding != selected.binding {
            return Ok(KeyPolicyDecision::Denied);
        }
        Ok(KeyPolicyDecision::Eligible)
    }

    async fn committed_material(
        &self,
        request: KeyPolicyRequest,
        refreshing: bool,
    ) -> Result<Option<CustodyMaterialRequest>, KeyPolicyError> {
        if request.acquisition_ref.tenant_id.as_option() != Some(&request.tenant_id)
            || request.credential_operation_id.value.is_empty()
            || request.credential_generation == 0
        {
            return Ok(None);
        }
        let Ok(stream) = acquisition_stream_id(&request.acquisition_ref) else {
            return Ok(None);
        };
        let Some(state) = read_acquisition(&self.acquisitions, &stream)
            .await
            .map_err(|_| KeyPolicyError::Unavailable)?
        else {
            return Ok(None);
        };
        let Some(acquisition) = state.present() else {
            return Ok(None);
        };
        let matches_operation = match acquisition.phase.as_ref() {
            Some(Phase::Dispatched(operation)) => operation.as_ref() == &request.credential_operation_id,
            Some(Phase::Succeeded(success)) if !refreshing => {
                success.credential_operation_id.as_option() == Some(&request.credential_operation_id)
                    && success.access_metadata.credential_generation == request.credential_generation
            }
            _ => false,
        };
        let Some(acceptance) = acquisition.acceptance.as_option() else {
            return Ok(None);
        };
        if !matches_operation
            || acquisition.acquisition_ref.as_option() != Some(&request.acquisition_ref)
            || acceptance.correlation_id.as_option() != Some(&request.correlation_id)
        {
            return Ok(None);
        }
        Ok(Some(CustodyMaterialRequest {
            operation: CustodyOperationRef {
                acquisition_ref: MessageField::some(request.acquisition_ref),
                credential_operation_id: MessageField::some(request.credential_operation_id),
            },
            acceptance: acceptance.clone(),
            credential_generation: request.credential_generation,
            correlation_id: request.correlation_id,
        }))
    }
}

fn binding_refusal(error: BindingError) -> Result<KeyPolicyDecision, KeyPolicyError> {
    match error {
        BindingError::Denied | BindingError::Stale => Ok(KeyPolicyDecision::Denied),
        BindingError::Unavailable => Err(KeyPolicyError::Unavailable),
    }
}
