//! Authoritative refresh-profile resolution for the Credential Broker.
//!
//! [`AuthoritativeRefreshProfile`] composes the pinned Connector release,
//! ProviderApp, current credential history and purpose-bound client
//! authentication into the [`RefreshProfile`] the write-ahead coordinator
//! needs. Every fact comes from an owning history; the caller supplies only
//! the admitted request and the already selected credential.
//!
//! Client-secret and private-key material stays behind the narrow
//! [`ClientAuthenticationSource`] port until a custody reader exists.
//! Discovered endpoints are read from the ProviderApp's pinned discovery
//! snapshot by [`PinnedDiscoveryEndpoints`], never from a fresh fetch.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;

use sha2::{Digest as _, Sha256};
use trogon_std::NowV7;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ClientAuthenticationMethod, CredentialOperationId, Digest, Issuer, ProviderAppRef,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorReleaseStanding, CredentialRoleKind, OAuthProfile, RefreshOmissionSemantics,
    ScopeOmission, o_auth_profile,
};
use trogonai_connections_proto::connections::v1alpha1::{ConnectionLifecycle, authentication};
#[cfg(any(feature = "connector-authority", test))]
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{
    AuthorizationServerDiscovery, ProviderAppKind, ProviderAppLifecycle, grant_client_app, provider_app_kind,
};
use trogonai_credential_broker_proto::v1alpha1::acquisition_method;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialKind, CredentialLifecycle, CredentialPurpose};

use crate::broker::admission::{AdmissionError, ConnectionHistory, UnavailableFacts};
use crate::broker::ports::{CustodyMaterialRequest, KeyPolicyRequest};
use crate::provider_grants::{ClientAuthentication, OAuthResponseSpec, TokenEndpoint};

use super::read::{validate_request, validate_selected};
use super::{
    AuthoritativeCredentialHistory, BrokerMaterialError, RefreshProfile, RefreshProfileError, RefreshProfileSource,
    SelectedCredential,
};

/// The ProviderApp facts a refresh profile needs, read from the app's
/// authoritative stream at one revision.
#[derive(Clone, Debug, PartialEq)]
pub struct RefreshAppFacts {
    pub app_ref: ProviderAppRef,
    pub lifecycle: ProviderAppLifecycle,
    pub issuer: Issuer,
    pub kind: Option<ProviderAppKind>,
    pub discovery: Option<AuthorizationServerDiscovery>,
    pub stream_revision: u64,
}

/// Reads the authoritative ProviderApp facts for one pinned app reference.
pub trait RefreshAppSource: Send + Sync {
    fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> impl Future<Output = Result<RefreshAppFacts, RefreshProfileError>> + Send;
}

/// The purpose-bound client credential named by a ProviderApp.
///
/// The implementation must resolve the referenced credential as the
/// ProviderApp's own client secret or private-key material, never as a
/// caller-selected secret. A missing source fails closed.
#[derive(Clone, Debug)]
pub struct ClientAuthenticationRequest {
    pub app_ref: ProviderAppRef,
    pub client_id: String,
    pub method: ClientAuthenticationMethod,
    pub credential_ref: SecretRef,
    pub credential_kind: CredentialKind,
    pub token_endpoint: TokenEndpoint,
    pub issuer: String,
    /// Trusted operation context for the ProviderApp credential's own key
    /// policy and correlated store read. The adapter replaces the generation
    /// with the resolved client credential's current version.
    pub key_policy: KeyPolicyRequest,
}

/// Produces the client authentication for one refresh token-endpoint call.
pub trait ClientAuthenticationSource: Send + Sync {
    fn authenticate(
        &self,
        request: &ClientAuthenticationRequest,
    ) -> impl Future<Output = Result<ClientAuthentication, RefreshProfileError>> + Send;
}

impl<A: ClientAuthenticationSource + ?Sized> ClientAuthenticationSource for Arc<A> {
    async fn authenticate(
        &self,
        request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        self.as_ref().authenticate(request).await
    }
}

/// The token endpoint and issuer parsed from a pinned discovery document.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredOAuthEndpoints {
    pub issuer: String,
    pub token_endpoint: String,
}

/// Resolves endpoints for a release that discovers them. The repository does
/// not own a discovery-document parser, so production wiring fails closed
/// until one is supplied.
pub trait DiscoveredOAuthEndpointSource: Send + Sync {
    fn endpoints(
        &self,
        app: &RefreshAppFacts,
    ) -> impl Future<Output = Result<DiscoveredOAuthEndpoints, RefreshProfileError>> + Send;
}

/// Typed fail-closed client authentication for a deployment that has no
/// custody reader for ProviderApp client-secret or private-key material.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableClientAuthentication;

impl ClientAuthenticationSource for UnavailableClientAuthentication {
    async fn authenticate(
        &self,
        _request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

/// Typed fail-closed discovery for a deployment that has no pinned metadata
/// parser.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableDiscoveredEndpoints;

impl DiscoveredOAuthEndpointSource for UnavailableDiscoveredEndpoints {
    async fn endpoints(&self, _app: &RefreshAppFacts) -> Result<DiscoveredOAuthEndpoints, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

/// Reads the token endpoint from the ProviderApp's pinned discovery snapshot.
///
/// The snapshot bytes are digest-checked before parsing, the document issuer
/// must equal the app issuer, and the caller still pins the returned endpoint
/// to the discovery record's acknowledged origins.
#[derive(Clone, Copy, Debug, Default)]
pub struct PinnedDiscoveryEndpoints;

impl DiscoveredOAuthEndpointSource for PinnedDiscoveryEndpoints {
    async fn endpoints(&self, app: &RefreshAppFacts) -> Result<DiscoveredOAuthEndpoints, RefreshProfileError> {
        let discovery = app.discovery.as_ref().ok_or(RefreshProfileError::Invalid)?;
        let snapshot = discovery.snapshot.as_option().ok_or(RefreshProfileError::Invalid)?;
        let digest = snapshot.digest.as_option().ok_or(RefreshProfileError::Invalid)?;
        let snapshot_issuer = snapshot.issuer.as_option().ok_or(RefreshProfileError::Invalid)?;
        if digest.algorithm != "sha256"
            || digest.value.len() != 32
            || snapshot.metadata.is_empty()
            || snapshot.metadata.len() > MAX_DISCOVERY_METADATA_LEN
            || Sha256::digest(&snapshot.metadata).as_slice() != digest.value.as_slice()
            || snapshot_issuer.value != app.issuer.value
            || snapshot
                .specification_revision
                .as_option()
                .is_none_or(|revision| revision.value.is_empty())
        {
            return Err(RefreshProfileError::Invalid);
        }
        let document: AuthorizationServerMetadataDocument =
            serde_json::from_slice(&snapshot.metadata).map_err(|_| RefreshProfileError::Invalid)?;
        if document.issuer != app.issuer.value || document.token_endpoint.is_empty() {
            return Err(RefreshProfileError::Invalid);
        }
        Ok(DiscoveredOAuthEndpoints {
            issuer: document.issuer,
            token_endpoint: document.token_endpoint,
        })
    }
}

#[derive(serde::Deserialize)]
struct AuthorizationServerMetadataDocument {
    issuer: String,
    token_endpoint: String,
}

impl RefreshAppSource for UnavailableFacts {
    async fn app(&self, _reference: &ProviderAppRef) -> Result<RefreshAppFacts, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

impl ClientAuthenticationSource for UnavailableFacts {
    async fn authenticate(
        &self,
        _request: &ClientAuthenticationRequest,
    ) -> Result<ClientAuthentication, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

impl DiscoveredOAuthEndpointSource for UnavailableFacts {
    async fn endpoints(&self, _app: &RefreshAppFacts) -> Result<DiscoveredOAuthEndpoints, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

/// Resolves a refresh profile from the authoritative Connector, credential
/// and ProviderApp histories.
pub struct AuthoritativeRefreshProfile<H, A, C, M, D, G = trogon_std::UuidV7Generator> {
    connections: H,
    apps: A,
    credentials: C,
    client_authentication: M,
    discovered_endpoints: D,
    operation_ids: G,
}

impl<H, A, C, M, D> AuthoritativeRefreshProfile<H, A, C, M, D> {
    pub fn new(connections: H, apps: A, credentials: C, client_authentication: M, discovered_endpoints: D) -> Self {
        Self {
            connections,
            apps,
            credentials,
            client_authentication,
            discovered_endpoints,
            operation_ids: trogon_std::UuidV7Generator,
        }
    }
}

impl<H, A, C, M, D, G> AuthoritativeRefreshProfile<H, A, C, M, D, G> {
    /// Uses a caller-supplied operation-id generator.
    pub fn with_operation_ids(
        connections: H,
        apps: A,
        credentials: C,
        client_authentication: M,
        discovered_endpoints: D,
        operation_ids: G,
    ) -> Self {
        Self {
            connections,
            apps,
            credentials,
            client_authentication,
            discovered_endpoints,
            operation_ids,
        }
    }
}

impl<H, A, C, M, D, G> RefreshProfileSource for AuthoritativeRefreshProfile<H, A, C, M, D, G>
where
    H: ConnectionHistory,
    A: RefreshAppSource,
    C: AuthoritativeCredentialHistory,
    M: ClientAuthenticationSource,
    D: DiscoveredOAuthEndpointSource,
    G: NowV7 + Send + Sync,
{
    async fn profile(
        &self,
        request: &CustodyMaterialRequest,
        selected: &SelectedCredential,
    ) -> Result<RefreshProfile, RefreshProfileError> {
        validate_request(request).map_err(map_material)?;
        validate_selected(request, selected).map_err(map_material)?;

        let connection_ref = request
            .acceptance
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;
        let release_ref = connection_ref
            .connector_release_ref
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;
        let role = request
            .acceptance
            .credential_role
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;

        let connection = self
            .connections
            .connection(&connection_ref)
            .await
            .map_err(map_admission)?;
        if connection.connection_ref != connection_ref
            || connection.stream_revision == 0
            || connection.lifecycle != ConnectionLifecycle::Active
            || connection_ref.configuration_digest.as_option() != Some(&connection.configuration_digest)
            || connection.configuration.connector_release_ref.as_option() != Some(&release_ref)
            || connection.provider_app_ref != connection.configuration.provider_app_ref.as_option().cloned()
            || connection.authorization.authorization_generation != request.acceptance.authorization_generation
        {
            return Err(RefreshProfileError::Denied);
        }
        if !connection
            .authorization
            .bindings
            .iter()
            .any(|binding| binding == &selected.binding)
        {
            return Err(RefreshProfileError::Denied);
        }
        let app_ref = connection.provider_app_ref.clone().ok_or(RefreshProfileError::Denied)?;
        let admitted_method = request
            .acceptance
            .method
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let Some(acquisition_method::Method::StoredOauth(stored)) = admitted_method.method.as_ref() else {
            return Err(RefreshProfileError::Denied);
        };
        if stored.provider_app_ref.as_option() != Some(&app_ref) {
            return Err(RefreshProfileError::Denied);
        }
        let granted_authority = connection
            .authorization
            .granted_authority
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;

        let release = self.connections.release(&release_ref).await.map_err(map_admission)?;
        if release.release_ref != release_ref
            || release.stream_revision == 0
            || !matches!(
                release.standing,
                ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
            )
        {
            return Err(RefreshProfileError::Denied);
        }
        let definition = &release.definition;
        let (method, mcp_resource) = match connection.configuration.authentication.method.as_ref() {
            Some(authentication::Method::OauthAuthorizationGrant(_)) => {
                (AuthenticationMethod::OauthAuthorizationCode, None)
            }
            Some(authentication::Method::McpOauth(mcp)) => {
                let resource = mcp
                    .resource_uri
                    .as_option()
                    .map(|resource| resource.value.clone())
                    .ok_or(RefreshProfileError::Invalid)?;
                let issuer = mcp
                    .issuer
                    .as_option()
                    .map(|issuer| issuer.value.clone())
                    .ok_or(RefreshProfileError::Invalid)?;
                if resource.is_empty() || issuer.is_empty() {
                    return Err(RefreshProfileError::Invalid);
                }
                (AuthenticationMethod::McpOauth, Some((resource, issuer)))
            }
            _ => return Err(RefreshProfileError::Invalid),
        };
        if !definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
        {
            return Err(RefreshProfileError::Invalid);
        }
        let role_definition = definition
            .credential_roles
            .iter()
            .find(|candidate| candidate.role.as_option() == Some(&role))
            .ok_or(RefreshProfileError::Invalid)?;
        if role_definition.kind.as_known() != Some(CredentialRoleKind::OauthTokenSet)
            || role_definition.authentication_method.as_known() != Some(method)
        {
            return Err(RefreshProfileError::Invalid);
        }
        let oauth = definition.oauth.as_option().ok_or(RefreshProfileError::Invalid)?;
        let refresh_token_omission = match oauth.refresh.as_option() {
            None => super::RefreshTokenOmission::Consumed,
            Some(refresh) => match refresh.omission_semantics.as_known() {
                Some(RefreshOmissionSemantics::Consumed) => super::RefreshTokenOmission::Consumed,
                Some(RefreshOmissionSemantics::KeepCurrent)
                    if matches!(oauth.endpoints.as_ref(), Some(o_auth_profile::Endpoints::Declared(_))) =>
                {
                    super::RefreshTokenOmission::KeepCurrent
                }
                _ => return Err(RefreshProfileError::Invalid),
            },
        };

        let app = self.apps.app(&app_ref).await?;
        if app.app_ref != app_ref || app.stream_revision == 0 || app.lifecycle != ProviderAppLifecycle::Active {
            return Err(RefreshProfileError::Denied);
        }
        let client = client_facts(&app)?;
        if client.issuer != app.issuer.value {
            return Err(RefreshProfileError::Invalid);
        }
        if !oauth
            .client_authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(client.method))
        {
            return Err(RefreshProfileError::Invalid);
        }
        if let Some((_, mcp_issuer)) = &mcp_resource
            && mcp_issuer != &app.issuer.value
        {
            return Err(RefreshProfileError::Invalid);
        }

        let token_endpoint = self
            .token_endpoint(oauth, &app, &client, &definition.egress_hosts)
            .await?;
        let scope = match oauth.scope_omission.as_known() {
            Some(ScopeOmission::GrantEqualsRequest) => None,
            // A probe is a separate provider call this workflow does not own.
            // Retaining the current grant on omission would fabricate it.
            _ => return Err(RefreshProfileError::Invalid),
        };
        let fixed_parameters = fixed_parameters(oauth)?;
        let response = OAuthResponseSpec::from_profile(oauth).map_err(|_| RefreshProfileError::Invalid)?;

        let client_authentication = match &client.credential {
            None => ClientAuthentication::None {
                client_id: Some(client.client_id.clone()),
            },
            Some((credential_ref, credential_kind)) => {
                if credential_ref == &selected.secret_ref {
                    return Err(RefreshProfileError::Denied);
                }
                let credential = self
                    .credentials
                    .load(credential_ref)
                    .await
                    .map_err(|_| RefreshProfileError::Unavailable)?
                    .ok_or(RefreshProfileError::Denied)?;
                if credential.kind != *credential_kind
                    || credential.purpose != CredentialPurpose::Live
                    || credential.lifecycle != CredentialLifecycle::Active
                    || credential.current_version.secret.as_option() != Some(credential_ref)
                    || credential.current_version.version == 0
                    || credential.unsettled_refresh.is_some()
                {
                    return Err(RefreshProfileError::Denied);
                }
                let authentication = self
                    .client_authentication
                    .authenticate(&ClientAuthenticationRequest {
                        app_ref: app_ref.clone(),
                        client_id: client.client_id.clone(),
                        method: client.method,
                        credential_ref: credential_ref.clone(),
                        credential_kind: *credential_kind,
                        token_endpoint: token_endpoint.clone(),
                        issuer: app.issuer.value.clone(),
                        key_policy: super::read::key_policy_request(request).map_err(map_material)?,
                    })
                    .await?;
                validate_client_authentication(&authentication, &client.client_id, client.method)?;
                authentication
            }
        };

        let current = self
            .credentials
            .load(&selected.secret_ref)
            .await
            .map_err(|_| RefreshProfileError::Unavailable)?
            .ok_or(RefreshProfileError::Denied)?;
        if current.kind != CredentialKind::OauthTokenSet
            || current.purpose != CredentialPurpose::Live
            || current.lifecycle != CredentialLifecycle::Active
            || current.current_version.secret.as_option() != Some(&selected.secret_ref)
            || current.current_version.version != selected.store_ref.version().get()
            || !super::is_live_token_set_at(
                &selected.store_ref,
                &selected.secret_ref,
                current.current_version.version,
            )
            || current.bundle_generation != selected.bundle_generation
            || current.last_fence != selected.last_fence
            || current.unsettled_refresh.is_some()
        {
            return Err(RefreshProfileError::Unavailable);
        }

        let custody_operation = request
            .operation
            .credential_operation_id
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let operation_id = CredentialOperationId {
            value: format!("refresh-{}-{}", custody_operation.value, self.operation_ids.now_v7()),
        };
        let fence = selected.last_fence.checked_add(1).ok_or(RefreshProfileError::Invalid)?;

        Ok(RefreshProfile {
            operation_id,
            fence,
            token_endpoint,
            client_authentication,
            scope,
            resource: mcp_resource.map(|(resource, _)| resource),
            fixed_parameters,
            response,
            refresh_token_omission,
            granted_authority,
            issuer: app.issuer.value,
            store_ref: selected.store_ref.clone(),
            seal_binding: selected.seal_binding.clone(),
        })
    }
}

impl<H, A, C, M, D, G> AuthoritativeRefreshProfile<H, A, C, M, D, G>
where
    D: DiscoveredOAuthEndpointSource,
{
    async fn token_endpoint(
        &self,
        oauth: &OAuthProfile,
        app: &RefreshAppFacts,
        client: &ClientFacts,
        egress_hosts: &[EgressHost],
    ) -> Result<TokenEndpoint, RefreshProfileError> {
        match oauth.endpoints.as_ref() {
            Some(o_auth_profile::Endpoints::Declared(endpoints)) => {
                if client.discovery_digest.is_some() || app.discovery.is_some() {
                    return Err(RefreshProfileError::Invalid);
                }
                let issuer = endpoints
                    .issuer
                    .as_option()
                    .map(|issuer| issuer.value.as_str())
                    .ok_or(RefreshProfileError::Invalid)?;
                if issuer != app.issuer.value {
                    return Err(RefreshProfileError::Invalid);
                }
                let endpoint = TokenEndpoint::from_declared(endpoints).map_err(|_| RefreshProfileError::Invalid)?;
                require_endpoint_host(&endpoint, egress_hosts)?;
                Ok(endpoint)
            }
            Some(o_auth_profile::Endpoints::Discovered(_)) => {
                let discovery = app.discovery.as_ref().ok_or(RefreshProfileError::Invalid)?;
                let snapshot = discovery.snapshot.as_option().ok_or(RefreshProfileError::Invalid)?;
                let snapshot_issuer = snapshot.issuer.as_option().ok_or(RefreshProfileError::Invalid)?;
                let expected_digest = client.discovery_digest.as_ref().ok_or(RefreshProfileError::Invalid)?;
                if snapshot_issuer.value != app.issuer.value || snapshot.digest.as_option() != Some(expected_digest) {
                    return Err(RefreshProfileError::Invalid);
                }
                let discovered = self.discovered_endpoints.endpoints(app).await?;
                if discovered.issuer != app.issuer.value || discovered.token_endpoint.is_empty() {
                    return Err(RefreshProfileError::Invalid);
                }
                let endpoint =
                    TokenEndpoint::parse(&discovered.token_endpoint).map_err(|_| RefreshProfileError::Invalid)?;
                require_endpoint_host(&endpoint, &discovery.endpoint_origins)?;
                Ok(endpoint)
            }
            None => Err(RefreshProfileError::Invalid),
        }
    }
}

/// The reviewed client-credentials grant target and the runtime facts needed
/// to acquire one machine access token.
#[derive(Clone, Debug)]
pub struct ClientCredentialsProfile {
    pub operation_id: CredentialOperationId,
    pub token_endpoint: TokenEndpoint,
    pub client_authentication: ClientAuthentication,
    pub scope: Vec<String>,
    pub resources: Vec<String>,
    pub audiences: Vec<String>,
    pub fixed_parameters: Vec<(String, String)>,
    pub response: OAuthResponseSpec,
    pub issuer: String,
}

/// Resolves a client-credentials grant from authoritative Connection,
/// ProviderApp and release facts.
pub trait ClientCredentialsProfileSource: Send + Sync {
    fn profile(
        &self,
        request: &CustodyMaterialRequest,
    ) -> impl Future<Output = Result<ClientCredentialsProfile, RefreshProfileError>> + Send;
}

/// Production client-credentials profile for a reviewed declared-endpoint
/// `GrantAccessTarget`.
pub struct AuthoritativeClientCredentialsProfile<H, A, C, M, G = trogon_std::UuidV7Generator> {
    connections: H,
    apps: A,
    credentials: C,
    client_authentication: M,
    operation_ids: G,
}

impl<H, A, C, M> AuthoritativeClientCredentialsProfile<H, A, C, M> {
    pub fn new(connections: H, apps: A, credentials: C, client_authentication: M) -> Self {
        Self {
            connections,
            apps,
            credentials,
            client_authentication,
            operation_ids: trogon_std::UuidV7Generator,
        }
    }
}

impl<H, A, C, M, G> AuthoritativeClientCredentialsProfile<H, A, C, M, G> {
    /// Uses a caller-supplied operation-id generator.
    pub fn with_operation_ids(
        connections: H,
        apps: A,
        credentials: C,
        client_authentication: M,
        operation_ids: G,
    ) -> Self {
        Self {
            connections,
            apps,
            credentials,
            client_authentication,
            operation_ids,
        }
    }
}

impl<H, A, C, M, G> ClientCredentialsProfileSource for AuthoritativeClientCredentialsProfile<H, A, C, M, G>
where
    H: ConnectionHistory,
    A: RefreshAppSource,
    C: AuthoritativeCredentialHistory,
    M: ClientAuthenticationSource,
    G: NowV7 + Send + Sync,
{
    async fn profile(&self, request: &CustodyMaterialRequest) -> Result<ClientCredentialsProfile, RefreshProfileError> {
        validate_request(request).map_err(map_material)?;
        let connection_ref = request
            .acceptance
            .connection_ref
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;
        let release_ref = connection_ref
            .connector_release_ref
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;
        let role = request
            .acceptance
            .credential_role
            .as_option()
            .cloned()
            .ok_or(RefreshProfileError::Denied)?;

        let connection = self
            .connections
            .connection(&connection_ref)
            .await
            .map_err(map_admission)?;
        if connection.connection_ref != connection_ref
            || connection.stream_revision == 0
            || connection.lifecycle != ConnectionLifecycle::Active
            || connection_ref.configuration_digest.as_option() != Some(&connection.configuration_digest)
            || connection.configuration.connector_release_ref.as_option() != Some(&release_ref)
            || connection.provider_app_ref != connection.configuration.provider_app_ref.as_option().cloned()
            || connection.authorization.authorization_generation != request.acceptance.authorization_generation
        {
            return Err(RefreshProfileError::Denied);
        }
        if !connection.authorization.bindings.iter().any(|binding| {
            binding.role.as_option() == Some(&role)
                && binding.binding_generation > 0
                && binding.secret_ref.as_option().is_some()
        }) {
            return Err(RefreshProfileError::Denied);
        }
        let app_ref = connection.provider_app_ref.clone().ok_or(RefreshProfileError::Denied)?;
        let Some(acquisition_method::Method::ClientCredentials(admitted)) = request
            .acceptance
            .method
            .as_option()
            .and_then(|method| method.method.as_ref())
        else {
            return Err(RefreshProfileError::Denied);
        };
        if admitted.provider_app_ref.as_option() != Some(&app_ref) {
            return Err(RefreshProfileError::Denied);
        }

        let release = self.connections.release(&release_ref).await.map_err(map_admission)?;
        if release.release_ref != release_ref
            || release.stream_revision == 0
            || !matches!(
                release.standing,
                ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
            )
        {
            return Err(RefreshProfileError::Denied);
        }
        let definition = &release.definition;
        if !definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(AuthenticationMethod::ClientCredentials))
        {
            return Err(RefreshProfileError::Invalid);
        }
        let role_definition = definition
            .credential_roles
            .iter()
            .find(|candidate| candidate.role.as_option() == Some(&role))
            .ok_or(RefreshProfileError::Invalid)?;
        if role_definition.kind.as_known() != Some(CredentialRoleKind::OauthTokenSet)
            || role_definition.authentication_method.as_known() != Some(AuthenticationMethod::ClientCredentials)
        {
            return Err(RefreshProfileError::Invalid);
        }
        let oauth = definition.oauth.as_option().ok_or(RefreshProfileError::Invalid)?;
        let target = definition
            .client_credentials
            .as_option()
            .ok_or(RefreshProfileError::Invalid)?;
        let Some(o_auth_profile::Endpoints::Declared(endpoints)) = oauth.endpoints.as_ref() else {
            return Err(RefreshProfileError::Invalid);
        };
        if target.expected_recipient.is_empty() {
            return Err(RefreshProfileError::Invalid);
        }

        let app = self.apps.app(&app_ref).await?;
        if app.app_ref != app_ref
            || app.stream_revision == 0
            || app.lifecycle != ProviderAppLifecycle::Active
            || app.discovery.is_some()
        {
            return Err(RefreshProfileError::Denied);
        }
        let client = grant_client_facts(&app)?;
        if client.issuer != app.issuer.value
            || client.method == ClientAuthenticationMethod::None
            || !oauth
                .client_authentication_methods
                .iter()
                .any(|candidate| candidate.as_known() == Some(client.method))
        {
            return Err(RefreshProfileError::Invalid);
        }

        let issuer = endpoints
            .issuer
            .as_option()
            .map(|issuer| issuer.value.as_str())
            .ok_or(RefreshProfileError::Invalid)?;
        if issuer != app.issuer.value {
            return Err(RefreshProfileError::Invalid);
        }
        let token_endpoint = TokenEndpoint::from_declared(endpoints).map_err(|_| RefreshProfileError::Invalid)?;
        require_endpoint_host(&token_endpoint, &definition.egress_hosts)?;

        let authority = connection
            .authorization
            .granted_authority
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let scope: Vec<String> = authority
            .scopes
            .iter()
            .map(|scope| scope.value.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if scope.iter().any(String::is_empty)
            || (!client.scope_ceiling.is_empty() && scope.iter().any(|value| !client.scope_ceiling.contains(value)))
        {
            return Err(RefreshProfileError::Invalid);
        }
        let resources = target
            .resources
            .iter()
            .map(|resource| resource.value.clone())
            .collect::<Vec<_>>();
        let audiences = target.audiences.clone();
        if resources.iter().any(String::is_empty) || audiences.iter().any(String::is_empty) {
            return Err(RefreshProfileError::Invalid);
        }
        let mut seen = BTreeSet::new();
        let mut fixed_parameters = Vec::new();
        for parameter in &target.fixed_parameters {
            if !valid_fixed_parameter_key(&parameter.key)
                || parameter.value.len() > 1024
                || parameter.value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
                || !seen.insert(parameter.key.clone())
            {
                return Err(RefreshProfileError::Invalid);
            }
            fixed_parameters.push((parameter.key.clone(), parameter.value.clone()));
        }
        let response = OAuthResponseSpec::from_profile(oauth).map_err(|_| RefreshProfileError::Invalid)?;

        let client_authentication = match &client.credential {
            None => return Err(RefreshProfileError::Invalid),
            Some((credential_ref, credential_kind)) => {
                let credential = self
                    .credentials
                    .load(credential_ref)
                    .await
                    .map_err(|_| RefreshProfileError::Unavailable)?
                    .ok_or(RefreshProfileError::Denied)?;
                if credential.kind != *credential_kind
                    || credential.purpose != CredentialPurpose::Live
                    || credential.lifecycle != CredentialLifecycle::Active
                    || credential.current_version.secret.as_option() != Some(credential_ref)
                    || credential.current_version.version == 0
                    || credential.unsettled_refresh.is_some()
                {
                    return Err(RefreshProfileError::Denied);
                }
                let authentication = self
                    .client_authentication
                    .authenticate(&ClientAuthenticationRequest {
                        app_ref: app_ref.clone(),
                        client_id: client.client_id.clone(),
                        method: client.method,
                        credential_ref: credential_ref.clone(),
                        credential_kind: *credential_kind,
                        token_endpoint: token_endpoint.clone(),
                        issuer: app.issuer.value.clone(),
                        key_policy: super::read::key_policy_request(request).map_err(map_material)?,
                    })
                    .await?;
                validate_client_authentication(&authentication, &client.client_id, client.method)?;
                authentication
            }
        };

        let custody_operation = request
            .operation
            .credential_operation_id
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let operation_id = CredentialOperationId {
            value: format!(
                "client-credentials-{}-{}",
                custody_operation.value,
                self.operation_ids.now_v7()
            ),
        };

        Ok(ClientCredentialsProfile {
            operation_id,
            token_endpoint,
            client_authentication,
            scope,
            resources,
            audiences,
            fixed_parameters,
            response,
            issuer: app.issuer.value,
        })
    }
}

impl ClientCredentialsProfileSource for UnavailableFacts {
    async fn profile(
        &self,
        _request: &CustodyMaterialRequest,
    ) -> Result<ClientCredentialsProfile, RefreshProfileError> {
        Err(RefreshProfileError::Unavailable)
    }
}

struct ClientFacts {
    client_id: String,
    issuer: String,
    method: ClientAuthenticationMethod,
    credential: Option<(SecretRef, CredentialKind)>,
    discovery_digest: Option<Digest>,
    scope_ceiling: Vec<String>,
}

fn client_facts(app: &RefreshAppFacts) -> Result<ClientFacts, RefreshProfileError> {
    let kind = app.kind.as_ref().ok_or(RefreshProfileError::Invalid)?;
    let (client_id, issuer, method, credential, discovery_digest, scope_ceiling) = match kind.kind.as_ref() {
        Some(provider_app_kind::Kind::OauthClient(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            let credential =
                client_credential(method, client.client_secret.as_option(), client.signing_key.as_option())?;
            (
                client.client_id.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                credential,
                client.discovery_snapshot_digest.as_option().cloned(),
                client.scope_ceiling.iter().map(|scope| scope.value.clone()).collect(),
            )
        }
        Some(provider_app_kind::Kind::ClientIdMetadataDocument(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            let credential = match method {
                ClientAuthenticationMethod::None => {
                    if client.signing_key.as_option().is_some() {
                        return Err(RefreshProfileError::Invalid);
                    }
                    None
                }
                ClientAuthenticationMethod::PrivateKeyJwt => Some((
                    client
                        .signing_key
                        .as_option()
                        .cloned()
                        .ok_or(RefreshProfileError::Invalid)?,
                    CredentialKind::PrivateKey,
                )),
                _ => return Err(RefreshProfileError::Invalid),
            };
            (
                client.document_url.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                credential,
                client.discovery_snapshot_digest.as_option().cloned(),
                Vec::new(),
            )
        }
        Some(provider_app_kind::Kind::DynamicClient(client)) => {
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(RefreshProfileError::Invalid)?;
            let credential =
                client_credential(method, client.client_secret.as_option(), client.signing_key.as_option())?;
            (
                client.client_id.clone(),
                client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?,
                method,
                credential,
                client.discovery_snapshot_digest.as_option().cloned(),
                Vec::new(),
            )
        }
        Some(provider_app_kind::Kind::GrantClient(_) | provider_app_kind::Kind::InstallationApp(_)) | None => {
            return Err(RefreshProfileError::Invalid);
        }
    };
    if client_id.is_empty() || issuer.value.is_empty() {
        return Err(RefreshProfileError::Invalid);
    }
    Ok(ClientFacts {
        client_id,
        issuer: issuer.value,
        method,
        credential,
        discovery_digest,
        scope_ceiling,
    })
}

/// Client facts for a non-browser grant. A `GrantClientApp` is the reviewed
/// machine-client shape; the other non-installation kinds keep their browser
/// client facts.
fn grant_client_facts(app: &RefreshAppFacts) -> Result<ClientFacts, RefreshProfileError> {
    let kind = app.kind.as_ref().ok_or(RefreshProfileError::Invalid)?;
    let Some(provider_app_kind::Kind::GrantClient(client)) = kind.kind.as_ref() else {
        return client_facts(app);
    };
    let (method, credential) = match client.client_authentication.as_ref() {
        Some(grant_client_app::ClientAuthentication::ClientSecretBasic(secret)) => (
            ClientAuthenticationMethod::ClientSecretBasic,
            Some((secret.as_ref().clone(), CredentialKind::ClientSecret)),
        ),
        Some(grant_client_app::ClientAuthentication::ClientSecretPost(secret)) => (
            ClientAuthenticationMethod::ClientSecretPost,
            Some((secret.as_ref().clone(), CredentialKind::ClientSecret)),
        ),
        Some(grant_client_app::ClientAuthentication::SigningKey(key)) => (
            ClientAuthenticationMethod::PrivateKeyJwt,
            Some((key.as_ref().clone(), CredentialKind::PrivateKey)),
        ),
        None => return Err(RefreshProfileError::Invalid),
    };
    let issuer = client.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?;
    if client.client_id.is_empty() || issuer.value.is_empty() {
        return Err(RefreshProfileError::Invalid);
    }
    Ok(ClientFacts {
        client_id: client.client_id.clone(),
        issuer: issuer.value,
        method,
        credential,
        discovery_digest: None,
        scope_ceiling: client.scope_ceiling.iter().map(|scope| scope.value.clone()).collect(),
    })
}

fn client_credential(
    method: ClientAuthenticationMethod,
    client_secret: Option<&SecretRef>,
    signing_key: Option<&SecretRef>,
) -> Result<Option<(SecretRef, CredentialKind)>, RefreshProfileError> {
    match method {
        ClientAuthenticationMethod::None => {
            if client_secret.is_some() || signing_key.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(None)
        }
        ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => {
            if signing_key.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(Some((
                client_secret.cloned().ok_or(RefreshProfileError::Invalid)?,
                CredentialKind::ClientSecret,
            )))
        }
        ClientAuthenticationMethod::PrivateKeyJwt => {
            if client_secret.is_some() {
                return Err(RefreshProfileError::Invalid);
            }
            Ok(Some((
                signing_key.cloned().ok_or(RefreshProfileError::Invalid)?,
                CredentialKind::PrivateKey,
            )))
        }
        ClientAuthenticationMethod::Unspecified => Err(RefreshProfileError::Invalid),
    }
}

fn validate_client_authentication(
    authentication: &ClientAuthentication,
    client_id: &str,
    method: ClientAuthenticationMethod,
) -> Result<(), RefreshProfileError> {
    let valid = match (method, authentication) {
        (
            ClientAuthenticationMethod::ClientSecretBasic,
            ClientAuthentication::ClientSecretBasic {
                client_id: actual,
                client_secret,
            },
        )
        | (
            ClientAuthenticationMethod::ClientSecretPost,
            ClientAuthentication::ClientSecretPost {
                client_id: actual,
                client_secret,
            },
        ) => actual == client_id && !client_secret.as_str().is_empty(),
        (
            ClientAuthenticationMethod::PrivateKeyJwt,
            ClientAuthentication::PrivateKeyJwt {
                client_id: actual,
                assertion,
            },
        ) => actual == client_id && !assertion.as_str().is_empty(),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(RefreshProfileError::Invalid)
    }
}

fn fixed_parameters(oauth: &OAuthProfile) -> Result<Vec<(String, String)>, RefreshProfileError> {
    let mut seen = BTreeSet::new();
    let mut parameters = Vec::new();
    if let Some(request_parameters) = oauth.request_parameters.as_option() {
        for parameter in &request_parameters.refresh {
            if !valid_fixed_parameter_key(&parameter.key)
                || parameter.value.len() > 1024
                || parameter.value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
                || !seen.insert(parameter.key.clone())
            {
                return Err(RefreshProfileError::Invalid);
            }
            parameters.push((parameter.key.clone(), parameter.value.clone()));
        }
    }
    Ok(parameters)
}

fn valid_fixed_parameter_key(key: &str) -> bool {
    const RESERVED: [&str; 27] = [
        "access_token",
        "assertion",
        "authorization_details",
        "client_assertion",
        "client_assertion_type",
        "client_id",
        "client_secret",
        "code",
        "code_challenge",
        "code_challenge_method",
        "code_verifier",
        "grant_type",
        "id_token_hint",
        "login_hint",
        "nonce",
        "password",
        "redirect_uri",
        "refresh_token",
        "request",
        "request_uri",
        "resource",
        "response_mode",
        "response_type",
        "scope",
        "state",
        "token",
        "username",
    ];
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_lowercase()
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && key.len() <= 64
        && !RESERVED.contains(&key)
}

fn require_endpoint_host(endpoint: &TokenEndpoint, hosts: &[EgressHost]) -> Result<(), RefreshProfileError> {
    let port = endpoint
        .as_url()
        .port_or_known_default()
        .ok_or(RefreshProfileError::Invalid)?;
    let host = endpoint.host();
    if host.is_empty()
        || !hosts
            .iter()
            .any(|candidate| candidate.host == host && candidate.port == u32::from(port))
    {
        return Err(RefreshProfileError::Invalid);
    }
    Ok(())
}

fn map_material(error: BrokerMaterialError) -> RefreshProfileError {
    match error {
        BrokerMaterialError::BindingUnavailable | BrokerMaterialError::Unavailable => RefreshProfileError::Unavailable,
        BrokerMaterialError::IntegrityFailure | BrokerMaterialError::MalformedMaterial => RefreshProfileError::Invalid,
        _ => RefreshProfileError::Denied,
    }
}

fn map_admission(error: AdmissionError) -> RefreshProfileError {
    match error {
        AdmissionError::Unavailable | AdmissionError::Stale => RefreshProfileError::Unavailable,
        AdmissionError::Denied(_) => RefreshProfileError::Denied,
    }
}

/// Maps a protected ProviderApp fold into the refresh profile's app facts.
///
/// The `connector-authority` adapter calls this after `load_app`; keeping the
/// mapping pure lets the identity and field checks be tested without a
/// JetStream fixture.
#[cfg(any(feature = "connector-authority", test))]
fn refresh_app_facts(
    reference: &ProviderAppRef,
    app: &ProviderApp,
    stream_revision: u64,
) -> Result<RefreshAppFacts, RefreshProfileError> {
    if app.provider_app_id.as_option() != reference.provider_app_id.as_option()
        || app.resource_parent.as_option() != reference.resource_parent.as_option()
    {
        return Err(RefreshProfileError::Denied);
    }
    let lifecycle = app.lifecycle.as_known().ok_or(RefreshProfileError::Invalid)?;
    let issuer = app.issuer.as_option().cloned().ok_or(RefreshProfileError::Invalid)?;
    if issuer.value.is_empty() {
        return Err(RefreshProfileError::Invalid);
    }
    Ok(RefreshAppFacts {
        app_ref: reference.clone(),
        lifecycle,
        issuer,
        kind: app.kind.as_option().cloned(),
        discovery: app.discovery.as_option().cloned(),
        stream_revision,
    })
}

#[cfg(feature = "connector-authority")]
impl RefreshAppSource for trogon_connector_control::runtime::ConnectorRuntime {
    async fn app(&self, reference: &ProviderAppRef) -> Result<RefreshAppFacts, RefreshProfileError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let id = reference
            .provider_app_id
            .as_option()
            .ok_or(RefreshProfileError::Denied)?;
        let (state, revision) = self
            .load_app(parent, &id.value)
            .await
            .map_err(|_| RefreshProfileError::Unavailable)?;
        let app = state.present().ok_or(RefreshProfileError::Denied)?;
        refresh_app_facts(reference, app, revision.unwrap_or(0))
    }
}

#[cfg(test)]
mod tests;

mod constants;
use constants::MAX_DISCOVERY_METADATA_LEN;
