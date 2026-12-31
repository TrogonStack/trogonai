use std::time::SystemTime;

use buffa::MessageField;
use trogon_secret_store::SecretStoreTokenSetGet;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, credential_resource_parent,
};
use trogonai_credential_broker_proto::custody::v1alpha1::{
    CredentialRefreshRef, CustodyOperationRef, custody_operation_receipt,
};
use trogonai_credential_broker_proto::state::v1alpha1::acquisition::Phase;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, credential_subject};

use crate::broker::acquisition::read_acquisition;
use crate::broker::custody_runtime::read_custody;
use crate::broker::runtime::timestamp_reached;
use crate::broker::store::{acquisition_stream_id, custody_stream_id};
use crate::broker::{BrokerStores, CustodyOperationState};
use crate::broker_material::{
    CredentialHistoryRecovery, KvLiveTokenSetOwnerStore, LiveTokenSetOwnerError, LiveTokenSetOwnerRegistry,
    LiveTokenSetOwnerResolver, RecoveryError, RecoveryOutcome, RecoveryRequest, StoreTokenSetCandidate,
    TenantBoundSecretVersion, TokenSetOpener, TokenSetSealBinding,
};

use super::{ConnectorAuthorities, ConnectorAuthoritiesError, ScopedCredentialHistory};
use NativeOAuthRecoveryProgress::{Ignored, Pending, Settled};

mod delivery;
pub use delivery::{NativeOAuthRecoveryDeliveryError, NativeOAuthRecoveryWorker};

/// Settles refreshes linked by protected Broker custody and confirmed by credential history.
pub struct NativeOAuthRecovery<S, O> {
    history: ScopedCredentialHistory,
    owners: LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>,
    stores: BrokerStores,
    candidates: StoreTokenSetCandidate<S, O>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeOAuthRecoveryProgress {
    Ignored,
    Pending,
    Settled(RecoveryOutcome),
}

#[derive(Debug, thiserror::Error)]
pub enum NativeOAuthRecoveryError {
    #[error("the linked Broker custody or acquisition history is unavailable")]
    BrokerHistory,
    #[error("the linked credential history is unavailable")]
    CredentialHistory,
    #[error("the original token-set version could not be resolved")]
    Owner(#[from] LiveTokenSetOwnerError),
    #[error(transparent)]
    Settlement(#[from] RecoveryError),
}

impl ConnectorAuthorities {
    /// Assembles recovery using the same protected custody readers as acquisition.
    pub fn stored_oauth_recovery<S, O>(
        &self,
        stores: BrokerStores,
        token_sets: S,
        opener: O,
    ) -> Result<NativeOAuthRecovery<S, O>, ConnectorAuthoritiesError> {
        let history = self
            .credentials
            .0
            .as_deref()
            .ok_or(ConnectorAuthoritiesError::MissingOAuthBindingHistories)?;
        let owners = self
            .live_token_set_owners
            .as_deref()
            .ok_or(ConnectorAuthoritiesError::MissingLiveTokenSetOwners)?;
        Ok(NativeOAuthRecovery::new(
            stores,
            history.clone(),
            owners.clone(),
            token_sets,
            opener,
        ))
    }
}

impl<S, O> NativeOAuthRecovery<S, O> {
    pub(crate) fn new(
        stores: BrokerStores,
        history: ScopedCredentialHistory,
        owners: LiveTokenSetOwnerRegistry<KvLiveTokenSetOwnerStore>,
        token_sets: S,
        opener: O,
    ) -> Self {
        Self {
            history,
            owners,
            stores,
            candidates: StoreTokenSetCandidate::new(token_sets, opener),
        }
    }
}

impl<S, O> NativeOAuthRecovery<S, O>
where
    S: SecretStoreTokenSetGet,
    O: TokenSetOpener,
{
    /// A delivery is only a hint. The protected histories establish its authority before any material read.
    pub async fn recover_exact(
        &self,
        operation: &CustodyOperationRef,
        link: &CredentialRefreshRef,
        observed_at: SystemTime,
    ) -> Result<NativeOAuthRecoveryProgress, NativeOAuthRecoveryError> {
        let (Some(inputs), Some(project), Some(secret), Some(refresh_id)) = (
            link.recovery_inputs.as_option(),
            link.resource_parent.as_option(),
            link.secret_ref.as_option(),
            link.refresh_operation_id.as_option(),
        ) else {
            return Ok(Ignored);
        };
        let Some(authority) = inputs.granted_authority.as_option() else {
            return Ok(Ignored);
        };
        let (Some(reference), Some(operation_id)) = (
            operation.acquisition_ref.as_option(),
            operation.credential_operation_id.as_option(),
        ) else {
            return Ok(Ignored);
        };
        let Some(tenant) = reference.tenant_id.as_option() else {
            return Ok(Ignored);
        };
        let Ok(custody_stream) = custody_stream_id(operation) else {
            return Ok(Ignored);
        };
        let custody = read_custody(&self.stores.custody, &custody_stream)
            .await
            .map_err(|_| NativeOAuthRecoveryError::BrokerHistory)?;
        let Some(custody) = custody.as_ref() else {
            return Ok(Ignored);
        };
        let Some(claim) = custody
            .present()
            .filter(|state| custody.operation_ref() == Some(operation) && state.linked_refreshes.contains(link))
            .and_then(|state| state.claim.as_option())
        else {
            return Ok(Ignored);
        };
        let Some(correlation_id) = claim.correlation_id.as_option() else {
            return Ok(Ignored);
        };
        let Ok(acquisition_stream) = acquisition_stream_id(reference) else {
            return Ok(Ignored);
        };
        let acquisition = read_acquisition(&self.stores.acquisition, &acquisition_stream)
            .await
            .map_err(|_| NativeOAuthRecoveryError::BrokerHistory)?;
        let Some(acquisition) = acquisition.as_ref().and_then(|state| state.present()) else {
            return Ok(Ignored);
        };
        if acquisition.acquisition_ref.as_option() != Some(reference) {
            return Ok(Ignored);
        }
        let phase_matches = match acquisition.phase.as_ref() {
            Some(Phase::Dispatched(id) | Phase::OutcomeUnknown(id)) => id.as_ref() == operation_id,
            Some(Phase::Succeeded(success)) => success.credential_operation_id.as_option() == Some(operation_id),
            _ => false,
        };
        if !phase_matches {
            return Ok(Ignored);
        }
        let Some(acceptance) = acquisition
            .acceptance
            .as_option()
            .filter(|acceptance| acceptance.correlation_id.as_option() == Some(correlation_id))
        else {
            return Ok(Ignored);
        };
        let Some(connection) = acceptance
            .connection_ref
            .as_option()
            .filter(|connection| connection.resource_parent.as_option() == Some(project))
        else {
            return Ok(Ignored);
        };
        let Some(connection_id) = connection.connection_id.as_option().filter(|id| !id.value.is_empty()) else {
            return Ok(Ignored);
        };

        let parent = CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(project.clone()))),
        };
        let history = self.history.for_parent(parent.clone());
        let snapshot = history
            .load(secret)
            .await
            .map_err(|_| NativeOAuthRecoveryError::CredentialHistory)?;
        let Some(credential) = snapshot.present() else {
            return Ok(Ignored);
        };
        if !matches!(
            credential.subject.as_option().and_then(|subject| subject.subject.as_ref()),
            Some(credential_subject::Subject::ConnectionRef(subject))
                if subject.connection_id.as_option() == Some(connection_id)
                    && subject.resource_parent.as_option() == Some(project)
        ) {
            return Ok(Ignored);
        }
        if !matches!(
            credential.unsettled_refresh.as_option(),
            Some(dispatch) if dispatch.operation_id.as_option() == Some(refresh_id)
                && dispatch.expected_bundle_generation == inputs.expected_bundle_generation
                && dispatch.fence == inputs.fence
        ) {
            let terminal = history
                .load_refresh_recovery_outcome(secret, refresh_id, inputs.expected_bundle_generation, inputs.fence)
                .await
                .map_err(|_| NativeOAuthRecoveryError::CredentialHistory)?;
            return Ok(match terminal {
                Some(outcome) => Settled(outcome),
                None if awaiting_dispatch(custody, credential, inputs.fence)
                    && !timestamp_reached(acceptance.deadline.as_option(), observed_at) =>
                {
                    Pending
                }
                None => Ignored,
            });
        }
        let original = SecretVersionRef {
            secret: MessageField::some(secret.clone()),
            version: inputs.original_store_version,
        };
        if credential.current_version.as_option() != Some(&original) {
            return Ok(Ignored);
        }
        let owner = LiveTokenSetOwnerResolver::new(self.owners.clone(), self.history.clone());
        let store_ref = owner
            .resolve(&TenantBoundSecretVersion {
                tenant_id: tenant.clone(),
                resource_parent: parent,
                secret_version: original,
            })
            .await?;
        let successor_generation = inputs
            .expected_bundle_generation
            .checked_add(1)
            .ok_or(RecoveryError::InvalidRequest)?;
        let seal_binding = TokenSetSealBinding::new(
            tenant.clone(),
            secret.clone(),
            CredentialPurpose::Live,
            successor_generation,
        )
        .map_err(|_| RecoveryError::InvalidRequest)?;
        let request = RecoveryRequest {
            secret_ref: secret.clone(),
            operation_id: refresh_id.clone(),
            expected_bundle_generation: inputs.expected_bundle_generation,
            fence: inputs.fence,
            requested_scope: inputs
                .requested_scope
                .as_option()
                .map(|scope| scope.scopes.iter().map(|value| value.value.clone()).collect()),
            store_ref,
            seal_binding,
            correlation_id: correlation_id.clone(),
        };
        let recovery = CredentialHistoryRecovery::new(history, &self.candidates);
        let outcome = recovery.recover_at(request, authority.clone(), observed_at).await?;
        Ok(match outcome {
            RecoveryOutcome::NotUnsettled => Pending,
            outcome => Settled(outcome),
        })
    }
}

fn awaiting_dispatch(custody: &CustodyOperationState, credential: &Credential, fence: u64) -> bool {
    credential.last_fence.unwrap_or_default() < fence
        && matches!(
            custody.present().and_then(|state| state.receipt.settlement.as_ref()),
            Some(custody_operation_receipt::Settlement::Pending(_))
        )
}
