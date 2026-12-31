//! Authoritative stored-OAuth credential binding.
//!
//! The base binding source resolves the Connection's current OAuth role
//! binding, loads the protected `secrets/credentials` fold for that exact
//! `SecretRef`, and asks a tenant-bound custody resolver for the store's own
//! reference. It never derives a store path from caller input.

use std::error::Error;
use std::future::Future;

use trogon_secret_store::TokenSetRef;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionRef, CredentialBinding, CredentialResourceParent, CredentialRoleName, ProviderAppRef,
    credential_resource_parent,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorReleaseStanding, CredentialRoleKind,
};
use trogonai_connections_proto::connections::v1alpha1::{ConnectionLifecycle, authentication};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionPurpose, acquisition_method, acquisition_purpose};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject, credential_subject,
};

use crate::broker::admission::{
    AdmissionError, AppObservation, ConnectionHistory, ConnectionObservation, ReleaseObservation, UnavailableFacts,
};
use crate::broker::custody_admission::{CustodyCredentialHistory, ScopedCustodyCredentialHistory};
use crate::broker::ports::CustodyMaterialRequest;
use crate::broker_credential_history::{CredentialHistoryRead, is_valid_secret_ref};

use super::history::system_time;
#[cfg(feature = "connector-authority")]
use crate::broker_material::DurableRefreshDispatch;
use crate::broker_material::{
    BindingError, CredentialBindingSource, SelectedCredential, TokenSetSealBinding, UnsettledRefreshFacts,
    is_live_token_set_at,
};

/// The authoritative credential-state facts stored-OAuth selection needs.
#[derive(Clone, Debug, PartialEq)]
pub struct OAuthCredentialState {
    pub secret_ref: SecretRef,
    pub kind: CredentialKind,
    pub purpose: CredentialPurpose,
    pub lifecycle: CredentialLifecycle,
    pub current_version: SecretVersionRef,
    /// The bundle's own version. A key-only reseal advances `current_version`
    /// without rewriting the bundle, so these versions may differ.
    pub bundle_version: Option<SecretVersionRef>,
    pub subject: CredentialSubject,
    pub resource_parent: CredentialResourceParent,
    pub bundle_generation: u64,
    pub last_fence: u64,
    pub unsettled_refresh: Option<UnsettledRefreshFacts>,
}

/// Reads the protected `secrets/credentials` fold for one live `SecretRef`.
pub trait OAuthCredentialStateSource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<Option<OAuthCredentialState>, Self::Error>> + Send;
}

/// Adapts the protected credential-history store to stored-OAuth selection.
#[derive(Clone, Copy, Debug)]
pub struct CredentialHistoryOAuthState<C> {
    inner: C,
}

impl<C> CredentialHistoryOAuthState<C> {
    pub fn new(inner: C) -> Self {
        Self { inner }
    }
}

impl<C> OAuthCredentialStateSource for CredentialHistoryOAuthState<C>
where
    C: CredentialHistoryRead,
{
    type Error = C::Error;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> Result<Option<OAuthCredentialState>, Self::Error> {
        let snapshot = self.inner.load(secret_ref).await?;
        Ok(snapshot
            .present()
            .filter(|credential| credential.resource_parent.as_option() == Some(parent))
            .map(oauth_credential_state))
    }
}

impl<S> OAuthCredentialStateSource for ScopedCustodyCredentialHistory<S>
where
    Self: CustodyCredentialHistory,
{
    type Error = <Self as CustodyCredentialHistory>::Error;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        secret_ref: &SecretRef,
    ) -> Result<Option<OAuthCredentialState>, Self::Error> {
        Ok(CustodyCredentialHistory::load(self, parent, secret_ref)
            .await?
            .as_ref()
            .map(oauth_credential_state))
    }
}

fn oauth_credential_state(credential: &Credential) -> OAuthCredentialState {
    OAuthCredentialState {
        secret_ref: credential.secret_ref.as_option().cloned().unwrap_or_default(),
        kind: credential.kind.as_known().unwrap_or_default(),
        purpose: credential.purpose.as_known().unwrap_or_default(),
        lifecycle: credential.lifecycle.as_known().unwrap_or_default(),
        current_version: credential.current_version.as_option().cloned().unwrap_or_default(),
        bundle_version: credential
            .bundle
            .as_option()
            .and_then(|bundle| bundle.secret_version_ref.as_option())
            .cloned(),
        subject: credential.subject.as_option().cloned().unwrap_or_default(),
        resource_parent: credential.resource_parent.as_option().cloned().unwrap_or_default(),
        bundle_generation: credential.bundle_generation.unwrap_or_default(),
        last_fence: credential.last_fence.unwrap_or_default(),
        unsettled_refresh: credential
            .unsettled_refresh
            .as_option()
            .map(|unsettled| UnsettledRefreshFacts {
                operation_id: unsettled
                    .operation_id
                    .as_option()
                    .map(|operation| operation.value.clone())
                    .unwrap_or_default(),
                expected_bundle_generation: unsettled.expected_bundle_generation,
                fence: unsettled.fence,
                outcome_unknown: unsettled.outcome_unknown,
                sender_expires_at: unsettled.sender_expires_at.as_option().and_then(system_time),
            }),
    }
}

/// The tenant-bound custody coordinates of one immutable secret version.
#[derive(Clone, Debug, PartialEq)]
pub struct TenantBoundSecretVersion {
    pub tenant_id: NodeId,
    pub resource_parent: CredentialResourceParent,
    pub secret_version: SecretVersionRef,
}

/// Resolves a tenant's opaque `SecretVersionRef` to the exact live token-set
/// reference recorded by custody.
///
/// A production implementation must read the custody state that recorded the
/// store identity when the staged token set was promoted. The public
/// `SecretRef` is not an OpenBao path and cannot be mapped by derivation. The
/// returned locator must use the live `token-sets/<secret_ref>` collection and
/// the exact selected version; it must never be a legacy credential reference.
pub trait OAuthStoreRefSource: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn resolve(
        &self,
        request: &TenantBoundSecretVersion,
    ) -> impl Future<Output = Result<TokenSetRef, Self::Error>> + Send;
}

impl OAuthStoreRefSource for UnavailableFacts {
    type Error = AdmissionError;

    async fn resolve(&self, _request: &TenantBoundSecretVersion) -> Result<TokenSetRef, Self::Error> {
        Err(Self::Error::Unavailable)
    }
}

/// Resolves the live Connection binding and protected token-set state.
#[derive(Clone, Copy, Debug)]
pub struct AuthoritativeOAuthBindings<H, C, M> {
    connections: H,
    credentials: C,
    store_refs: M,
}

impl<H, C, M> AuthoritativeOAuthBindings<H, C, M> {
    pub fn new(connections: H, credentials: C, store_refs: M) -> Self {
        Self {
            connections,
            credentials,
            store_refs,
        }
    }
}

struct AdmittedOAuth<'a> {
    tenant_id: &'a NodeId,
    connection_ref: &'a ConnectionRef,
    role: &'a CredentialRoleName,
    provider_app_ref: &'a ProviderAppRef,
    authorization_generation: u64,
    credential_generation: u64,
    purpose: &'a AcquisitionPurpose,
}

impl<'a> AdmittedOAuth<'a> {
    fn parse(request: &'a CustodyMaterialRequest) -> Result<Self, BindingError> {
        let acquisition = request
            .operation
            .acquisition_ref
            .as_option()
            .ok_or(BindingError::Denied)?;
        let tenant_id = acquisition
            .tenant_id
            .as_option()
            .filter(|tenant| !tenant.value.is_empty())
            .ok_or(BindingError::Denied)?;
        if request
            .operation
            .credential_operation_id
            .as_option()
            .is_none_or(|operation| operation.value.is_empty())
            || request.credential_generation == 0
        {
            return Err(BindingError::Denied);
        }
        let acceptance = &request.acceptance;
        if acceptance.authorization_generation == 0
            || acceptance.correlation_id.as_option() != Some(&request.correlation_id)
        {
            return Err(BindingError::Denied);
        }
        let connection_ref = acceptance.connection_ref.as_option().ok_or(BindingError::Denied)?;
        if connection_ref.connection_id.as_option().is_none()
            || connection_ref.configuration_digest.as_option().is_none()
            || connection_ref.connector_release_ref.as_option().is_none()
            || connection_ref.resource_parent.as_option().is_none()
        {
            return Err(BindingError::Denied);
        }
        let role = acceptance
            .credential_role
            .as_option()
            .filter(|role| !role.value.is_empty())
            .ok_or(BindingError::Denied)?;
        let purpose = acceptance.purpose.as_option().ok_or(BindingError::Denied)?;
        match purpose.purpose.as_ref() {
            Some(acquisition_purpose::Purpose::Initial(_)) => {}
            Some(acquisition_purpose::Purpose::Replacement(replacement)) => {
                let original = replacement
                    .original_acquisition_ref
                    .as_option()
                    .ok_or(BindingError::Denied)?;
                if original.tenant_id.as_option() != acquisition.tenant_id.as_option()
                    || original.resource_parent.as_option() != acquisition.resource_parent.as_option()
                    || original.acquisition_id.as_option() == acquisition.acquisition_id.as_option()
                    || replacement.rejected_credential_generation == 0
                {
                    return Err(BindingError::Denied);
                }
            }
            None => return Err(BindingError::Denied),
        }
        let method = acceptance
            .method
            .as_option()
            .and_then(|method| method.method.as_ref())
            .ok_or(BindingError::Denied)?;
        let acquisition_method::Method::StoredOauth(stored) = method else {
            return Err(BindingError::Denied);
        };
        let provider_app_ref = stored.provider_app_ref.as_option().ok_or(BindingError::Denied)?;
        Ok(Self {
            tenant_id,
            connection_ref,
            role,
            provider_app_ref,
            authorization_generation: acceptance.authorization_generation,
            credential_generation: request.credential_generation,
            purpose,
        })
    }
}

#[derive(Clone)]
struct ObservedBinding {
    connection: ConnectionObservation,
    release: ReleaseObservation,
    app: AppObservation,
    binding: CredentialBinding,
    credential: OAuthCredentialState,
}

impl<H, C, M> CredentialBindingSource for AuthoritativeOAuthBindings<H, C, M>
where
    H: ConnectionHistory,
    C: OAuthCredentialStateSource,
    M: OAuthStoreRefSource,
{
    async fn select(&self, request: &CustodyMaterialRequest) -> Result<SelectedCredential, BindingError> {
        self.select_observed(request).await.map(|(selected, _)| selected)
    }
}

impl<H, C, M> AuthoritativeOAuthBindings<H, C, M>
where
    H: ConnectionHistory,
    C: OAuthCredentialStateSource,
    M: OAuthStoreRefSource,
{
    #[cfg(feature = "connector-authority")]
    pub(crate) async fn select_for_key_policy(
        &self,
        request: &CustodyMaterialRequest,
        sender: Option<(&DurableRefreshDispatch, &TokenSetRef)>,
    ) -> Result<SelectedCredential, BindingError> {
        let (selected, unsettled) = self.select_observed(request).await?;
        if selected.lifecycle != CredentialLifecycle::Active {
            return Err(BindingError::Denied);
        }
        match (sender, unsettled) {
            (None, None) => Ok(selected),
            (Some((durable, original)), Some(unsettled)) => {
                let dispatch = durable.dispatch();
                if selected.store_ref == *original
                    && selected.secret_ref == dispatch.secret_ref
                    && unsettled.operation_id == dispatch.operation_id.value
                    && unsettled.expected_bundle_generation == dispatch.expected_bundle_generation
                    && unsettled.fence == dispatch.fence
                    && unsettled.sender_expires_at == Some(dispatch.sender_expires_at)
                    && !unsettled.outcome_unknown
                {
                    Ok(selected)
                } else {
                    Err(BindingError::Denied)
                }
            }
            _ => Err(BindingError::Denied),
        }
    }

    async fn select_observed(
        &self,
        request: &CustodyMaterialRequest,
    ) -> Result<(SelectedCredential, Option<UnsettledRefreshFacts>), BindingError> {
        let admitted = AdmittedOAuth::parse(request)?;
        let first = self.observe(&admitted).await?;
        let request = store_request(&admitted, &first.credential);
        let store_ref = self
            .store_refs
            .resolve(&request)
            .await
            .map_err(|_| BindingError::Unavailable)?;
        if !is_live_token_set_at(
            &store_ref,
            &first.credential.secret_ref,
            first.credential.current_version.version,
        ) {
            return Err(BindingError::Denied);
        }

        let second = self.observe(&admitted).await?;
        if !same_connection_authority(&first, &second) || first.credential != second.credential {
            return Err(BindingError::Stale);
        }
        if !is_live_token_set_at(
            &store_ref,
            &second.credential.secret_ref,
            second.credential.current_version.version,
        ) {
            return Err(BindingError::Denied);
        }

        let seal_binding = TokenSetSealBinding::new(
            admitted.tenant_id.clone(),
            second.credential.secret_ref.clone(),
            CredentialPurpose::Live,
            second.credential.bundle_generation,
        )
        .map_err(|_| BindingError::Denied)?;
        let unsettled = second.credential.unsettled_refresh;
        Ok((
            SelectedCredential {
                secret_ref: second.credential.secret_ref,
                store_ref,
                binding: second.binding,
                lifecycle: second.credential.lifecycle,
                bundle_generation: second.credential.bundle_generation,
                last_fence: second.credential.last_fence,
                unsettled_refresh: unsettled.is_some(),
                seal_binding,
            },
            unsettled,
        ))
    }
}

impl<H, C, M> AuthoritativeOAuthBindings<H, C, M>
where
    H: ConnectionHistory,
    C: OAuthCredentialStateSource,
{
    async fn observe(&self, admitted: &AdmittedOAuth<'_>) -> Result<ObservedBinding, BindingError> {
        let connection = self
            .connections
            .connection(admitted.connection_ref)
            .await
            .map_err(map_admission)?;
        validate_connection(admitted, &connection)?;
        let binding = role_binding(&connection, admitted.role)?;
        let release_ref = connection
            .connection_ref
            .connector_release_ref
            .as_option()
            .ok_or(BindingError::Denied)?;
        let release = self.connections.release(release_ref).await.map_err(map_admission)?;
        validate_release(admitted, &connection, &release)?;
        let app_ref = connection.provider_app_ref.as_ref().ok_or(BindingError::Denied)?;
        let app = self.connections.app(app_ref).await.map_err(map_admission)?;
        validate_app(&connection, &app)?;
        let secret_ref = binding.secret_ref.as_option().ok_or(BindingError::Denied)?;
        let project = connection
            .connection_ref
            .resource_parent
            .as_option()
            .ok_or(BindingError::Denied)?;
        let parent = CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(project.clone()))),
        };
        let credential = self
            .credentials
            .load(&parent, secret_ref)
            .await
            .map_err(|_| BindingError::Unavailable)?
            .ok_or(BindingError::Denied)?;
        validate_credential(admitted, &connection, &credential)?;
        Ok(ObservedBinding {
            connection,
            release,
            app,
            binding,
            credential,
        })
    }
}

fn validate_connection(admitted: &AdmittedOAuth<'_>, connection: &ConnectionObservation) -> Result<(), BindingError> {
    if &connection.connection_ref != admitted.connection_ref
        || connection.stream_revision == 0
        || connection.lifecycle != ConnectionLifecycle::Active
    {
        return Err(BindingError::Denied);
    }
    if connection.connection_ref.configuration_digest.as_option() != Some(&connection.configuration_digest)
        || connection.configuration.connector_release_ref.as_option()
            != connection.connection_ref.connector_release_ref.as_option()
        || connection.configuration.provider_app_ref.as_option() != connection.provider_app_ref.as_ref()
        || connection.provider_app_ref.as_ref() != Some(admitted.provider_app_ref)
    {
        return Err(BindingError::Denied);
    }
    if connection.authorization.authorization_generation != admitted.authorization_generation {
        return Err(BindingError::Stale);
    }
    match connection.configuration.authentication.method.as_ref() {
        Some(authentication::Method::OauthAuthorizationGrant(_) | authentication::Method::McpOauth(_)) => Ok(()),
        _ => Err(BindingError::Denied),
    }
}

fn role_binding(
    connection: &ConnectionObservation,
    role: &CredentialRoleName,
) -> Result<CredentialBinding, BindingError> {
    let mut bindings = connection
        .authorization
        .bindings
        .iter()
        .filter(|binding| binding.role.as_option() == Some(role));
    let binding = bindings.next().ok_or(BindingError::Denied)?;
    if bindings.next().is_some()
        || binding.binding_generation == 0
        || binding.borrowed
        || binding
            .secret_ref
            .as_option()
            .is_none_or(|secret_ref| !is_valid_secret_ref(secret_ref))
    {
        return Err(BindingError::Denied);
    }
    let binding = binding.clone();
    let secret_ref = binding.secret_ref.as_option().ok_or(BindingError::Denied)?;
    if connection.authorization.bindings.iter().any(|other| {
        other.binding_generation == 0 || other.borrowed || other.secret_ref.as_option() != Some(secret_ref)
    }) {
        return Err(BindingError::Denied);
    }
    Ok(binding)
}

fn validate_release(
    admitted: &AdmittedOAuth<'_>,
    connection: &ConnectionObservation,
    release: &ReleaseObservation,
) -> Result<(), BindingError> {
    let release_ref = connection
        .connection_ref
        .connector_release_ref
        .as_option()
        .ok_or(BindingError::Denied)?;
    if &release.release_ref != release_ref
        || release.stream_revision == 0
        || !matches!(
            release.standing,
            ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
        )
    {
        return Err(BindingError::Denied);
    }
    let method = match connection.configuration.authentication.method.as_ref() {
        Some(authentication::Method::OauthAuthorizationGrant(_)) => AuthenticationMethod::OauthAuthorizationCode,
        Some(authentication::Method::McpOauth(_)) => AuthenticationMethod::McpOauth,
        _ => return Err(BindingError::Denied),
    };
    if !release
        .definition
        .authentication_methods
        .iter()
        .any(|candidate| candidate.as_known() == Some(method))
    {
        return Err(BindingError::Denied);
    }
    let mut roles = release
        .definition
        .credential_roles
        .iter()
        .filter(|candidate| candidate.role.as_option() == Some(admitted.role));
    let role = roles.next().ok_or(BindingError::Denied)?;
    if role.kind.as_known() != Some(CredentialRoleKind::OauthTokenSet)
        || role.authentication_method.as_known() != Some(method)
        || roles.next().is_some()
    {
        return Err(BindingError::Denied);
    }
    Ok(())
}

fn validate_app(connection: &ConnectionObservation, app: &AppObservation) -> Result<(), BindingError> {
    if connection.provider_app_ref.as_ref() != Some(&app.app_ref)
        || app.stream_revision == 0
        || app.lifecycle != ProviderAppLifecycle::Active
    {
        return Err(BindingError::Denied);
    }
    Ok(())
}

fn validate_credential(
    admitted: &AdmittedOAuth<'_>,
    connection: &ConnectionObservation,
    credential: &OAuthCredentialState,
) -> Result<(), BindingError> {
    let binding = role_binding(connection, admitted.role)?;
    let secret_ref = binding.secret_ref.as_option().ok_or(BindingError::Denied)?;
    let parent = credential_parent(connection)?;
    let expected_subject = CredentialSubject {
        subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
            trogonai_secrets_credentials_proto::v1alpha1::CredentialConnectionSubject {
                resource_parent: connection.connection_ref.resource_parent.clone(),
                connection_id: connection.connection_ref.connection_id.clone(),
            },
        ))),
    };
    if &credential.secret_ref != secret_ref
        || credential.kind != CredentialKind::OauthTokenSet
        || credential.purpose != CredentialPurpose::Live
        || !matches!(
            credential.lifecycle,
            CredentialLifecycle::Active | CredentialLifecycle::Unusable
        )
        || credential.current_version.secret.as_option() != Some(secret_ref)
        || credential.current_version.version == 0
        || credential
            .bundle_version
            .as_ref()
            .is_none_or(|version| version.secret.as_option() != Some(secret_ref) || version.version == 0)
        || credential.resource_parent != parent
        || credential.subject != expected_subject
    {
        return Err(BindingError::Denied);
    }
    if credential.bundle_generation == 0 || credential.bundle_generation != admitted.credential_generation {
        return Err(BindingError::Stale);
    }
    if let Some(unsettled) = &credential.unsettled_refresh
        && (unsettled.operation_id.is_empty()
            || unsettled.fence == 0
            || unsettled.fence != credential.last_fence
            || unsettled.expected_bundle_generation != credential.bundle_generation)
    {
        return Err(BindingError::Denied);
    }
    if let Some(acquisition_purpose::Purpose::Replacement(replacement)) = admitted.purpose.purpose.as_ref()
        && (replacement.rejected_credential_generation == 0
            || admitted.credential_generation <= replacement.rejected_credential_generation)
    {
        return Err(BindingError::Stale);
    }
    Ok(())
}

fn credential_parent(connection: &ConnectionObservation) -> Result<CredentialResourceParent, BindingError> {
    let parent = connection
        .connection_ref
        .resource_parent
        .as_option()
        .ok_or(BindingError::Denied)?;
    Ok(CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(parent.clone()))),
    })
}

fn store_request(admitted: &AdmittedOAuth<'_>, credential: &OAuthCredentialState) -> TenantBoundSecretVersion {
    TenantBoundSecretVersion {
        tenant_id: admitted.tenant_id.clone(),
        resource_parent: credential.resource_parent.clone(),
        secret_version: credential.current_version.clone(),
    }
}

fn same_connection_authority(first: &ObservedBinding, second: &ObservedBinding) -> bool {
    first.connection.connection_ref == second.connection.connection_ref
        && first.connection.configuration_digest == second.connection.configuration_digest
        && first.connection.configuration == second.connection.configuration
        && first.connection.authorization == second.connection.authorization
        && first.connection.owner == second.connection.owner
        && first.connection.provider_app_ref == second.connection.provider_app_ref
        && first.connection.lifecycle == second.connection.lifecycle
        && first.connection.mcp_endpoint_origins == second.connection.mcp_endpoint_origins
        && first.connection.acknowledged_egress_hosts == second.connection.acknowledged_egress_hosts
        && first.release.release_ref == second.release.release_ref
        && first.release.standing == second.release.standing
        && first.release.definition == second.release.definition
        && first.app.app_ref == second.app.app_ref
        && first.app.lifecycle == second.app.lifecycle
        && first.binding == second.binding
}

fn map_admission(error: AdmissionError) -> BindingError {
    match error {
        AdmissionError::Unavailable => BindingError::Unavailable,
        AdmissionError::Denied(_) => BindingError::Denied,
        AdmissionError::Stale => BindingError::Stale,
    }
}

#[cfg(test)]
mod tests;
