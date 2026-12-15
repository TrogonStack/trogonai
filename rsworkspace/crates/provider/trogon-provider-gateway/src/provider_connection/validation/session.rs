//! Reconcile a Ready Session's primary route with live provider authority.
//! This check neither issues a grant nor releases a credential.

use trogon_decider_runtime::StreamRead;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::{ManagedReadyPlanIdentity, wire::plan::ResolvedModelRoute};
use trogon_session_store::{ReadyPlanAuthority, SessionFactCodec, SessionKey, SessionRuntime, wire};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

use super::super::{
    credential_release::ModelCredentialBinding, custody_inventory::ProviderCustodyInventory,
    history::ProviderConnectionHistory,
};
use super::{
    CredentialBindingId, ProviderConnectionId, ProviderConnectionState, ProviderValidationReceipts, Sha256Digest,
    TenantAccount, ValidatedCredentialPin, issuer::ApprovedOpenAiModel, responses_route, state_v1, v1alpha1,
};

/// The deployment binds one Session namespace to a tenant account. Neither
/// comes from the model request or its route.
pub struct SessionRoutes {
    tenant: TenantAccount,
    namespace: NatsToken,
    history: ProviderConnectionHistory,
    receipts: ProviderValidationReceipts,
    inventory: ProviderCustodyInventory,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionRouteError {
    #[error("the requested Session attempt is not currently authorized")]
    Attempt,
    #[error("the supplied attestation bytes do not match the Ready attempt")]
    Attestation,
    #[error("the managed route does not match the current provider connection")]
    Route,
    #[error("the current provider binding lacks matching validation and custody evidence")]
    Credential,
    #[error("provider route authority is unavailable")]
    Unavailable,
}

impl SessionRoutes {
    pub fn new(
        tenant: TenantAccount,
        namespace: NatsToken,
        history: ProviderConnectionHistory,
        receipts: ProviderValidationReceipts,
        inventory: ProviderCustodyInventory,
    ) -> Self {
        Self {
            tenant,
            namespace,
            history,
            receipts,
            inventory,
        }
    }

    /// Resolve the locator from SessionRuntime::authorize_ready_evidence through
    /// the trusted evidence store and supply its original bytes. Use the result
    /// only for comparing grant claims. The supervisor's Ready attestation,
    /// proof key, active grant, and current credential version still need
    /// independent checks at dispatch.
    pub async fn verify_ready<S, A, C>(
        &self,
        sessions: &SessionRuntime<S, A, C>,
        reader: &SubjectPrincipal,
        key: &SessionKey,
        attempt: &str,
        digest: &wire::Digest,
        attestation_bytes: &[u8],
    ) -> Result<(ManagedReadyPlanIdentity, ValidatedCredentialPin), SessionRouteError>
    where
        S: StreamRead<SessionKey>,
        A: ReadyPlanAuthority<PlanIdentity = ManagedReadyPlanIdentity>,
        C: SessionFactCodec,
    {
        if key.namespace() != &self.namespace {
            return Err(SessionRouteError::Attempt);
        }
        let current = || async {
            sessions
                .authorize_ready_evidence(reader, key, attempt, digest)
                .await
                .map_err(|_| SessionRouteError::Unavailable)?
                .ok_or(SessionRouteError::Attempt)
        };
        let observed = current().await?;
        if !observed.matches_attestation(attestation_bytes) {
            return Err(SessionRouteError::Attestation);
        }
        let identity = observed.identity();
        if identity.session_key() != key
            || digest.algorithm != "sha256"
            || identity.plan_digest().as_slice() != digest.value
        {
            return Err(SessionRouteError::Attempt);
        }
        let pin = self
            .check_binding(&identity.project_id().value, &identity.primary().route)
            .await?;
        let confirmed = current().await?;
        if confirmed.position() != observed.position()
            || confirmed.locator() != observed.locator()
            || !confirmed.matches_attestation(attestation_bytes)
            || confirmed.identity().session_key() != key
            || confirmed.identity().plan_digest() != identity.plan_digest()
            || confirmed.identity().route_digest() != identity.route_digest()
            || confirmed.identity().selection_digest() != identity.selection_digest()
        {
            return Err(SessionRouteError::Attempt);
        }
        Ok((confirmed.into_identity(), pin))
    }

    async fn check_binding(
        &self,
        project: &str,
        route: &ResolvedModelRoute,
    ) -> Result<ValidatedCredentialPin, SessionRouteError> {
        use SessionRouteError as Error;
        let connection = ProviderConnectionId::parse(&route.connection_id.value).map_err(|_| Error::Route)?;
        let binding = CredentialBindingId::parse(&route.credential_binding_id.value).map_err(|_| Error::Route)?;
        let current = || async {
            self.history
                .load_active(&self.tenant, &connection)
                .await
                .map_err(|_| Error::Unavailable)?
                .ok_or(Error::Route)
        };
        let (state, receipt) = current().await?;
        match_route(project, route, &state)?;
        let pin = self
            .receipts
            .active_credential_pin(&self.tenant, &state, &receipt)
            .await
            .map_err(|_| Error::Credential)?
            .ok_or(Error::Credential)?;
        let key = ModelCredentialBinding::new(self.tenant.clone(), connection.clone(), binding);
        let mappings = self
            .inventory
            .resolve(&key, &state)
            .await
            .map_err(|_| Error::Credential)?;
        if !mappings.matches_credential(&key, pin.credential_digest()) {
            return Err(Error::Credential);
        }
        if current().await? != (state, receipt) {
            return Err(Error::Route);
        }
        Ok(pin)
    }
}

fn match_route(
    project: &str,
    route: &ResolvedModelRoute,
    state: &ProviderConnectionState,
) -> Result<(), SessionRouteError> {
    use SessionRouteError::Route;
    let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
        return Err(Route);
    };
    let active = responses_route(state, v1alpha1::ProviderConnectionLifecycle::Active).ok_or(Route)?;
    let catalog = &route.catalog_pin;
    let digest = |value: &trogon_session_plan::wire::agent::Digest| {
        Sha256Digest::from_digest(&super::Digest {
            algorithm: value.algorithm.clone(),
            value: value.value.clone(),
        })
        .map_err(|_| Route)
    };
    let approved = ApprovedOpenAiModel::new(
        route.provider_model.value.clone(),
        catalog.version_ref.model_id.clone(),
        catalog.version_ref.version.clone(),
        digest(&catalog.definition_digest)?,
    )
    .map_err(|_| Route)?;
    if route.protocol.and_then(|value| value.as_known()) != Some(ProviderProtocol::OpenaiResponses)
        || route.provider_subject.is_set()
        || connection.configuration.parent.value != project
        || connection.routing_policy.eligibility.as_known() != Some(v1alpha1::ProviderRoutingEligibility::Enabled)
        || !approved.permits(&active)
        || active.connection_id != route.connection_id.value
        || active.binding_id != route.credential_binding_id.value
        || active.configuration_digest != digest(&route.connection_configuration_digest)?
        || active.binding_digest != digest(&route.credential_configuration_digest)?
    {
        return Err(Route);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
