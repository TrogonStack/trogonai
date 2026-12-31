//! Connector-history-backed admission sources for authorization-code custody.
//!
//! The exchange caller only supplies selectors. This module resolves the
//! authoritative attempt from its protected project history, then rechecks the
//! pinned release, ProviderApp, requested scope, callback and reviewed token
//! endpoint before the client-authentication adapter is called.

#![cfg(feature = "connector-authority")]

use std::collections::BTreeSet;
use std::future::Future;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_connector_control::authorization_attempts::AttemptStore;
use trogon_connector_control::consent_redirect::{AuthorizationMetadata, AuthorizationMetadataSource};
use trogon_connector_control::runtime::ConnectorRuntime;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, ClientAuthenticationMethod, ConnectorReleaseRef, Digest, ProjectResourceParent,
    ProviderAppRef, ProviderScope, provider_app_parent,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{AuthorizationAttemptPhase, AuthorizationRequest};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, OAuthProfile, PkceRequirement,
    ScopeNormalization, ScopeOmission, o_auth_profile,
};
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{ProviderAppLifecycle, ProviderAppOrigin, provider_app_kind};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::CredentialKind;

pub use super::admission::AttemptSourceError;
use super::admission::{
    AuthorizationAttemptSource, CodeExchangeProfileSource, ProfileSourceError, ReviewedCodeExchangeProfile,
};
use crate::TenantAccount;
use crate::broker_material::{
    ClientAuthenticationRequest, ClientAuthenticationSource, DiscoveredOAuthEndpointSource, PinnedDiscoveryEndpoints,
    RefreshAppFacts, RefreshProfileError,
};
use crate::provider_app_client_authentication::{
    CodeExchangeAuthenticationContextError, CodeExchangeAuthenticationContextSource,
};
use crate::provider_grants::{ClientAuthentication, OAuthResponseSpec, TokenEndpoint};

/// The read-only surface code exchange needs from the Connector's attempt owner.
pub trait ConnectorAttemptReader: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn read_attempt(
        &self,
        parent: &ProjectResourceParent,
        attempt_id: &str,
    ) -> impl Future<Output = Result<(Option<AuthorizationAttempt>, Option<u64>), Self::Error>> + Send;
}

impl<S: AttemptStore + Send + Sync> ConnectorAttemptReader for S {
    type Error = S::Error;

    async fn read_attempt(
        &self,
        parent: &ProjectResourceParent,
        attempt_id: &str,
    ) -> Result<(Option<AuthorizationAttempt>, Option<u64>), Self::Error> {
        let (state, revision) = self.load_attempt(parent, attempt_id).await?;
        Ok((state.into_present(), revision))
    }
}

/// Reads the exact protected attempt for one tenant/project.
///
/// `required_phase` lets the composition root use the same reader for a
/// specific lifecycle stage. The exchange endpoint uses
/// [`Self::for_exchange`], while stage recovery can read any phase.
#[derive(Clone)]
pub struct ConnectorAuthorizationAttemptSource<S> {
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    attempts: S,
    required_phase: Option<AuthorizationAttemptPhase>,
}

impl<S> ConnectorAuthorizationAttemptSource<S> {
    pub fn new(tenant: TenantAccount, parent: ProjectResourceParent, attempts: S) -> Self {
        Self {
            tenant,
            parent,
            attempts,
            required_phase: None,
        }
    }

    pub fn for_exchange(tenant: TenantAccount, parent: ProjectResourceParent, attempts: S) -> Self {
        Self {
            tenant,
            parent,
            attempts,
            required_phase: Some(AuthorizationAttemptPhase::Exchanging),
        }
    }
}

impl<S> AuthorizationAttemptSource for ConnectorAuthorizationAttemptSource<S>
where
    S: ConnectorAttemptReader,
{
    async fn load(
        &self,
        tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, AttemptSourceError> {
        if tenant != &self.tenant {
            return Ok(None);
        }
        let Some(parent) = attempt_ref.resource_parent.as_option() else {
            return Ok(None);
        };
        if parent != &self.parent {
            return Ok(None);
        }
        let Some(attempt_id) = attempt_ref.attempt_id.as_option() else {
            return Ok(None);
        };
        if attempt_id.value.is_empty() {
            return Ok(None);
        }

        let (state, revision) = self
            .attempts
            .read_attempt(parent, &attempt_id.value)
            .await
            .map_err(|_| AttemptSourceError::Unavailable)?;
        let Some(attempt) = state else {
            return Ok(None);
        };
        if revision.unwrap_or_default() == 0
            || attempt.attempt_id.as_option() != Some(attempt_id)
            || attempt.resource_parent.as_option() != Some(parent)
        {
            return Err(AttemptSourceError::Unavailable);
        }
        if self
            .required_phase
            .is_some_and(|required| attempt.phase.as_known() != Some(required))
        {
            return Ok(None);
        }
        Ok(Some(attempt))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConnectorExchangeHistoryError {
    #[error("connector release or app history is unavailable")]
    Unavailable,
}

/// The protected ConnectorRelease and ProviderApp reads the profile needs.
pub trait ConnectorExchangeHistory: Send + Sync {
    fn release(
        &self,
        reference: &ConnectorReleaseRef,
    ) -> impl Future<Output = Result<Option<(ConnectorRelease, u64)>, ConnectorExchangeHistoryError>> + Send;

    fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> impl Future<Output = Result<Option<(ProviderApp, u64)>, ConnectorExchangeHistoryError>> + Send;
}

impl ConnectorExchangeHistory for ConnectorRuntime {
    async fn release(
        &self,
        reference: &ConnectorReleaseRef,
    ) -> Result<Option<(ConnectorRelease, u64)>, ConnectorExchangeHistoryError> {
        let Some(parent) = reference.resource_parent.as_option() else {
            return Ok(None);
        };
        let Some(release_id) = reference.release_id.as_option() else {
            return Ok(None);
        };
        let (state, revision) = self
            .load_release(parent, &release_id.value)
            .await
            .map_err(|_| ConnectorExchangeHistoryError::Unavailable)?;
        Ok(state
            .present()
            .cloned()
            .map(|release| (release, revision.unwrap_or_default())))
    }

    async fn app(
        &self,
        reference: &ProviderAppRef,
    ) -> Result<Option<(ProviderApp, u64)>, ConnectorExchangeHistoryError> {
        let Some(parent) = reference.resource_parent.as_option() else {
            return Ok(None);
        };
        let Some(app_id) = reference.provider_app_id.as_option() else {
            return Ok(None);
        };
        let (state, revision) = self
            .load_app(parent, &app_id.value)
            .await
            .map_err(|_| ConnectorExchangeHistoryError::Unavailable)?;
        Ok(state.present().cloned().map(|app| (app, revision.unwrap_or_default())))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("registered callback metadata is unavailable")]
pub struct UnavailableCallbackMetadataError;

pub use UnavailableCallbackMetadataError as UnavailableCallbackMetadata;

impl AuthorizationMetadataSource for UnavailableCallbackMetadataError {
    type Error = UnavailableCallbackMetadataError;

    async fn authorization_metadata(&self, _app: &ProviderAppRef) -> Result<AuthorizationMetadata, Self::Error> {
        Err(UnavailableCallbackMetadataError)
    }
}

/// Resolves the reviewed code-exchange profile for the exact pinned release,
/// app and attempt request.
pub struct ConnectorCodeExchangeProfileSource<H, M, X, D, C> {
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    history: H,
    client_authentication: M,
    contexts: X,
    discovered_endpoints: D,
    callbacks: C,
}

impl<H, M, X, C> ConnectorCodeExchangeProfileSource<H, M, X, PinnedDiscoveryEndpoints, C> {
    pub fn new(
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        history: H,
        client_authentication: M,
        contexts: X,
        callbacks: C,
    ) -> Self {
        Self {
            tenant,
            parent,
            history,
            client_authentication,
            contexts,
            discovered_endpoints: PinnedDiscoveryEndpoints,
            callbacks,
        }
    }
}

impl<H, M, X, D, C> ConnectorCodeExchangeProfileSource<H, M, X, D, C> {
    pub fn with_discovered_endpoints(
        tenant: TenantAccount,
        parent: ProjectResourceParent,
        history: H,
        client_authentication: M,
        contexts: X,
        discovered_endpoints: D,
        callbacks: C,
    ) -> Self {
        Self {
            tenant,
            parent,
            history,
            client_authentication,
            contexts,
            discovered_endpoints,
            callbacks,
        }
    }
}

impl<H, M, X, D, C> CodeExchangeProfileSource for ConnectorCodeExchangeProfileSource<H, M, X, D, C>
where
    H: ConnectorExchangeHistory,
    M: ClientAuthenticationSource,
    X: CodeExchangeAuthenticationContextSource,
    D: DiscoveredOAuthEndpointSource,
    C: AuthorizationMetadataSource + Send + Sync,
{
    async fn profile(
        &self,
        tenant: &TenantAccount,
        connector_release: &ConnectorReleaseRef,
        provider_app: &ProviderAppRef,
        request: &AuthorizationRequest,
    ) -> Result<ReviewedCodeExchangeProfile, ProfileSourceError> {
        if tenant != &self.tenant {
            return Err(ProfileSourceError::Invalid);
        }
        require_reference_shape(connector_release, provider_app)?;

        let (release, release_revision) = self
            .history
            .release(connector_release)
            .await
            .map_err(|_| ProfileSourceError::Unavailable)?
            .ok_or(ProfileSourceError::Invalid)?;
        if release_revision == 0 {
            return Err(ProfileSourceError::Invalid);
        }
        let definition = verified_definition(connector_release, &release)?;
        let oauth = definition.oauth.as_option().ok_or(ProfileSourceError::Invalid)?;
        verify_authentication_method(definition, request)?;
        verify_resource(definition, request)?;

        let (app, app_revision) = self
            .history
            .app(provider_app)
            .await
            .map_err(|_| ProfileSourceError::Unavailable)?
            .ok_or(ProfileSourceError::Invalid)?;
        if app_revision == 0 {
            return Err(ProfileSourceError::Invalid);
        }
        let callback = self
            .callbacks
            .authorization_metadata(provider_app)
            .await
            .map_err(|_| ProfileSourceError::Unavailable)?;
        let callback = RegisteredCallback::parse(callback)?;
        let client = verified_app(&self.parent, provider_app, &app, &release, request, &callback)?;
        let redirect_uri = request.redirect_uri.as_option().ok_or(ProfileSourceError::Invalid)?;
        if redirect_uri.value != callback.uri
            || (!client.redirect_uris.is_empty() && !client.redirect_uris.contains(&redirect_uri.value))
        {
            return Err(ProfileSourceError::Invalid);
        }
        if !oauth
            .client_authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(client.method))
        {
            return Err(ProfileSourceError::Invalid);
        }
        verify_client_discovery(&app, &client, request, oauth)?;
        verify_scopes(oauth, &client, request)?;
        let pkce = oauth.pkce.as_known().ok_or(ProfileSourceError::Invalid)?;
        if pkce != PkceRequirement::S256 {
            return Err(ProfileSourceError::Invalid);
        }
        let scope_omission = oauth.scope_omission.as_known().ok_or(ProfileSourceError::Invalid)?;
        if scope_omission == ScopeOmission::Unspecified {
            return Err(ProfileSourceError::Invalid);
        }

        let token_endpoint = self
            .token_endpoint(oauth, &app, app_revision, &client, request, &definition.egress_hosts)
            .await?;
        let response = OAuthResponseSpec::from_profile(oauth).map_err(|_| ProfileSourceError::Invalid)?;
        let fixed_parameters = fixed_parameters(oauth)?;
        let refresh_optional = oauth
            .refresh
            .as_option()
            .is_some_and(|refresh| refresh.refresh_optional);

        let client_authentication = match client.method {
            ClientAuthenticationMethod::None => ClientAuthentication::None {
                client_id: Some(client.client_id.clone()),
            },
            _ => {
                let context = self
                    .contexts
                    .key_policy(tenant, connector_release, provider_app, request)
                    .await
                    .map_err(map_context)?;
                let (credential_ref, credential_kind) = client.credential.clone().ok_or(ProfileSourceError::Invalid)?;
                self.client_authentication
                    .authenticate(&ClientAuthenticationRequest {
                        app_ref: provider_app.clone(),
                        client_id: client.client_id.clone(),
                        method: client.method,
                        credential_ref,
                        credential_kind,
                        token_endpoint: token_endpoint.clone(),
                        issuer: app
                            .issuer
                            .as_option()
                            .map(|issuer| issuer.value.clone())
                            .unwrap_or_default(),
                        key_policy: context,
                    })
                    .await
                    .map_err(map_client_authentication)?
            }
        };
        if !matches_client_authentication(&client_authentication, &client.client_id, client.method) {
            return Err(ProfileSourceError::Invalid);
        }

        Ok(ReviewedCodeExchangeProfile {
            connector_release: connector_release.clone(),
            provider_app: provider_app.clone(),
            token_endpoint,
            client_authentication,
            response,
            fixed_parameters,
            issuer: app
                .issuer
                .as_option()
                .map(|issuer| issuer.value.clone())
                .unwrap_or_default(),
            scope_omission,
            pkce,
            refresh_optional,
        })
    }
}

impl<H, M, X, D, C> ConnectorCodeExchangeProfileSource<H, M, X, D, C>
where
    D: DiscoveredOAuthEndpointSource,
{
    async fn token_endpoint(
        &self,
        oauth: &OAuthProfile,
        app: &ProviderApp,
        app_revision: u64,
        client: &ClientBinding,
        request: &AuthorizationRequest,
        egress_hosts: &[EgressHost],
    ) -> Result<TokenEndpoint, ProfileSourceError> {
        match oauth.endpoints.as_ref() {
            Some(o_auth_profile::Endpoints::Declared(endpoints)) => {
                if app.discovery.is_set() || request.discovery.is_set() || client.discovery_snapshot_digest.is_some() {
                    return Err(ProfileSourceError::Invalid);
                }
                let issuer = endpoints.issuer.as_option().ok_or(ProfileSourceError::Invalid)?;
                if issuer != app.issuer.as_option().ok_or(ProfileSourceError::Invalid)? {
                    return Err(ProfileSourceError::Invalid);
                }
                let endpoint = TokenEndpoint::from_declared(endpoints).map_err(|_| ProfileSourceError::Invalid)?;
                require_endpoint_host(&endpoint, egress_hosts)?;
                Ok(endpoint)
            }
            Some(o_auth_profile::Endpoints::Discovered(_)) => {
                let discovery = app.discovery.as_option().ok_or(ProfileSourceError::Invalid)?;
                let snapshot = discovery.snapshot.as_option().ok_or(ProfileSourceError::Invalid)?;
                let snapshot_digest = snapshot.digest.as_option().ok_or(ProfileSourceError::Invalid)?;
                if client.discovery_snapshot_digest.as_ref() != Some(snapshot_digest) {
                    return Err(ProfileSourceError::Invalid);
                }
                let app_facts = RefreshAppFacts {
                    app_ref: ProviderAppRef {
                        provider_app_id: app.provider_app_id.clone(),
                        resource_parent: app.resource_parent.clone(),
                    },
                    lifecycle: app.lifecycle.as_known().ok_or(ProfileSourceError::Invalid)?,
                    issuer: app.issuer.as_option().cloned().ok_or(ProfileSourceError::Invalid)?,
                    kind: app.kind.as_option().cloned(),
                    discovery: app.discovery.as_option().cloned(),
                    stream_revision: app_revision,
                };
                let discovered = self
                    .discovered_endpoints
                    .endpoints(&app_facts)
                    .await
                    .map_err(map_discovery)?;
                let issuer = app.issuer.as_option().ok_or(ProfileSourceError::Invalid)?;
                if discovered.issuer != issuer.value || discovered.token_endpoint.is_empty() {
                    return Err(ProfileSourceError::Invalid);
                }
                let endpoint =
                    TokenEndpoint::parse(&discovered.token_endpoint).map_err(|_| ProfileSourceError::Invalid)?;
                require_endpoint_host(&endpoint, &discovery.endpoint_origins)?;
                Ok(endpoint)
            }
            None => Err(ProfileSourceError::Invalid),
        }
    }
}

#[derive(Clone, Debug)]
struct ClientBinding {
    client_id: String,
    method: ClientAuthenticationMethod,
    credential: Option<(SecretRef, CredentialKind)>,
    redirect_uris: Vec<String>,
    scope_ceiling: Vec<ProviderScope>,
    discovery_snapshot_digest: Option<Digest>,
}

#[derive(Clone, Debug)]
struct RegisteredCallback {
    uri: String,
    authority_host: String,
}

impl RegisteredCallback {
    fn parse(metadata: AuthorizationMetadata) -> Result<Self, ProfileSourceError> {
        if metadata.environment.is_empty()
            || metadata.environment.len() > 64
            || !is_printable_ascii(&metadata.environment)
        {
            return Err(ProfileSourceError::Unavailable);
        }
        let url = url::Url::parse(&metadata.callback_uri).map_err(|_| ProfileSourceError::Unavailable)?;
        let loopback = match url.host() {
            Some(url::Host::Ipv4(address)) => address == std::net::Ipv4Addr::LOCALHOST,
            Some(url::Host::Ipv6(address)) => address == std::net::Ipv6Addr::LOCALHOST,
            Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
            return Err(ProfileSourceError::Unavailable);
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err(ProfileSourceError::Unavailable);
        }
        let authority_host = authority_host(&url).ok_or(ProfileSourceError::Unavailable)?;
        Ok(Self {
            uri: metadata.callback_uri,
            authority_host,
        })
    }
}

fn require_reference_shape(
    connector_release: &ConnectorReleaseRef,
    provider_app: &ProviderAppRef,
) -> Result<(), ProfileSourceError> {
    if connector_release
        .release_id
        .as_option()
        .is_none_or(|id| id.value.is_empty())
        || connector_release.definition_digest.as_option().is_none()
        || connector_release.resource_parent.as_option().is_none()
        || provider_app
            .provider_app_id
            .as_option()
            .is_none_or(|id| id.value.is_empty())
        || provider_app.resource_parent.as_option().is_none()
    {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(())
}

fn verified_definition<'a>(
    reference: &ConnectorReleaseRef,
    release: &'a ConnectorRelease,
) -> Result<&'a ConnectorDefinition, ProfileSourceError> {
    if release.release_id.as_option() != reference.release_id.as_option()
        || release.resource_parent.as_option() != reference.resource_parent.as_option()
        || release.definition_digest.as_option() != reference.definition_digest.as_option()
    {
        return Err(ProfileSourceError::Invalid);
    }
    if !matches!(
        release.standing.as_known(),
        Some(ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated)
    ) {
        return Err(ProfileSourceError::Invalid);
    }
    let digest = reference
        .definition_digest
        .as_option()
        .ok_or(ProfileSourceError::Invalid)?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || release.definition_bytes.is_empty()
        || Sha256::digest(&release.definition_bytes).as_slice() != digest.value.as_slice()
    {
        return Err(ProfileSourceError::Invalid);
    }
    let definition = release.definition.as_option().ok_or(ProfileSourceError::Invalid)?;
    let decoded =
        ConnectorDefinition::decode_from_slice(&release.definition_bytes).map_err(|_| ProfileSourceError::Invalid)?;
    if &decoded != definition {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(definition)
}

fn verify_authentication_method(
    definition: &ConnectorDefinition,
    request: &AuthorizationRequest,
) -> Result<(), ProfileSourceError> {
    let required = if request.resource.is_set() {
        AuthenticationMethod::McpOauth
    } else {
        AuthenticationMethod::OauthAuthorizationCode
    };
    if !definition
        .authentication_methods
        .iter()
        .any(|method| method.as_known() == Some(required))
    {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(())
}

fn verify_resource(definition: &ConnectorDefinition, request: &AuthorizationRequest) -> Result<(), ProfileSourceError> {
    let Some(resource) = request.resource.as_option() else {
        let supports_oauth = definition
            .authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(AuthenticationMethod::OauthAuthorizationCode));
        let supports_mcp = definition
            .authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(AuthenticationMethod::McpOauth));
        if supports_mcp && !supports_oauth {
            return Err(ProfileSourceError::Invalid);
        }
        return Ok(());
    };
    if definition.mcp.as_option().is_none()
        || request
            .discovery
            .as_option()
            .and_then(|discovery| discovery.protected_resource_metadata_digest.as_option())
            .is_none()
    {
        return Err(ProfileSourceError::Invalid);
    }
    let parsed = url::Url::parse(&resource.value).map_err(|_| ProfileSourceError::Invalid)?;
    let host = parsed.host_str().ok_or(ProfileSourceError::Invalid)?;
    if parsed.scheme() != "https"
        || host != host.to_ascii_lowercase()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(())
}

fn verified_app(
    parent: &ProjectResourceParent,
    reference: &ProviderAppRef,
    app: &ProviderApp,
    release: &ConnectorRelease,
    request: &AuthorizationRequest,
    callback: &RegisteredCallback,
) -> Result<ClientBinding, ProfileSourceError> {
    let app_parent = reference
        .resource_parent
        .as_option()
        .ok_or(ProfileSourceError::Invalid)?;
    if app.provider_app_id.as_option() != reference.provider_app_id.as_option()
        || app.resource_parent.as_option() != Some(app_parent)
        || app.connector_id.as_option()
            != release
                .resource_parent
                .as_option()
                .and_then(|release_parent| release_parent.connector_id.as_option())
        || app.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
        || app.issuer.as_option() != request.expected_issuer.as_option()
    {
        return Err(ProfileSourceError::Invalid);
    }
    if app.lifecycle.as_known() != Some(ProviderAppLifecycle::Active) {
        return Err(ProfileSourceError::Invalid);
    }
    match app_parent.scope.as_ref() {
        Some(provider_app_parent::Scope::Project(project)) if project.as_ref() == parent => {}
        Some(provider_app_parent::Scope::Platform(_)) => {}
        _ => return Err(ProfileSourceError::Invalid),
    }
    let origin = app.origin.as_known().ok_or(ProfileSourceError::Invalid)?;
    let platform_managed = origin == ProviderAppOrigin::PlatformManaged;
    if platform_managed != matches!(app_parent.scope, Some(provider_app_parent::Scope::Platform(_))) {
        return Err(ProfileSourceError::Invalid);
    }
    client_binding(app, callback)
}

fn client_binding(app: &ProviderApp, callback: &RegisteredCallback) -> Result<ClientBinding, ProfileSourceError> {
    let kind = app
        .kind
        .as_option()
        .and_then(|kind| kind.kind.as_ref())
        .ok_or(ProfileSourceError::Invalid)?;
    let binding = match kind {
        provider_app_kind::Kind::OauthClient(client) => {
            if client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
                || client.redirect_uris.is_empty()
            {
                return Err(ProfileSourceError::Invalid);
            }
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(ProfileSourceError::Invalid)?;
            ClientBinding {
                client_id: client.client_id.clone(),
                method,
                credential: client_credential(
                    method,
                    client.client_secret.as_option(),
                    client.signing_key.as_option(),
                )?,
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: client.scope_ceiling.clone(),
                discovery_snapshot_digest: client.discovery_snapshot_digest.as_option().cloned(),
            }
        }
        provider_app_kind::Kind::ClientIdMetadataDocument(client) => {
            if app.origin.as_known() != Some(ProviderAppOrigin::PlatformManaged)
                || client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
            {
                return Err(ProfileSourceError::Invalid);
            }
            let document = url::Url::parse(&client.document_url).map_err(|_| ProfileSourceError::Invalid)?;
            if document.scheme() != "https"
                || document.host_str().is_none()
                || document.path().len() <= 1
                || !document.username().is_empty()
                || document.password().is_some()
                || document.query().is_some()
                || document.fragment().is_some()
                || authority_host(&document).as_deref() != Some(callback.authority_host.as_str())
            {
                return Err(ProfileSourceError::Invalid);
            }
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(ProfileSourceError::Invalid)?;
            if !matches!(
                method,
                ClientAuthenticationMethod::None | ClientAuthenticationMethod::PrivateKeyJwt
            ) {
                return Err(ProfileSourceError::Invalid);
            }
            let credential = match method {
                ClientAuthenticationMethod::None => {
                    if client.signing_key.is_set() {
                        return Err(ProfileSourceError::Invalid);
                    }
                    None
                }
                ClientAuthenticationMethod::PrivateKeyJwt => Some((
                    client
                        .signing_key
                        .as_option()
                        .cloned()
                        .ok_or(ProfileSourceError::Invalid)?,
                    CredentialKind::PrivateKey,
                )),
                _ => return Err(ProfileSourceError::Invalid),
            };
            ClientBinding {
                client_id: client.document_url.clone(),
                method,
                credential,
                redirect_uris: Vec::new(),
                scope_ceiling: Vec::new(),
                discovery_snapshot_digest: Some(
                    client
                        .discovery_snapshot_digest
                        .as_option()
                        .cloned()
                        .ok_or(ProfileSourceError::Invalid)?,
                ),
            }
        }
        provider_app_kind::Kind::DynamicClient(client) => {
            if client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
                || client.redirect_uris.is_empty()
            {
                return Err(ProfileSourceError::Invalid);
            }
            let method = client
                .client_authentication_method
                .as_known()
                .ok_or(ProfileSourceError::Invalid)?;
            ClientBinding {
                client_id: client.client_id.clone(),
                method,
                credential: client_credential(
                    method,
                    client.client_secret.as_option(),
                    client.signing_key.as_option(),
                )?,
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: Vec::new(),
                discovery_snapshot_digest: Some(
                    client
                        .discovery_snapshot_digest
                        .as_option()
                        .cloned()
                        .ok_or(ProfileSourceError::Invalid)?,
                ),
            }
        }
        provider_app_kind::Kind::GrantClient(_) | provider_app_kind::Kind::InstallationApp(_) => {
            return Err(ProfileSourceError::Invalid);
        }
    };
    if binding.client_id.is_empty() || !is_printable_ascii(&binding.client_id) {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(binding)
}

fn client_credential(
    method: ClientAuthenticationMethod,
    client_secret: Option<&SecretRef>,
    signing_key: Option<&SecretRef>,
) -> Result<Option<(SecretRef, CredentialKind)>, ProfileSourceError> {
    match method {
        ClientAuthenticationMethod::None => {
            if client_secret.is_some() || signing_key.is_some() {
                return Err(ProfileSourceError::Invalid);
            }
            Ok(None)
        }
        ClientAuthenticationMethod::ClientSecretBasic | ClientAuthenticationMethod::ClientSecretPost => {
            if signing_key.is_some() {
                return Err(ProfileSourceError::Invalid);
            }
            Ok(Some((
                client_secret.cloned().ok_or(ProfileSourceError::Invalid)?,
                CredentialKind::ClientSecret,
            )))
        }
        ClientAuthenticationMethod::PrivateKeyJwt => {
            if client_secret.is_some() {
                return Err(ProfileSourceError::Invalid);
            }
            Ok(Some((
                signing_key.cloned().ok_or(ProfileSourceError::Invalid)?,
                CredentialKind::PrivateKey,
            )))
        }
        ClientAuthenticationMethod::Unspecified => Err(ProfileSourceError::Invalid),
    }
}

fn verify_client_discovery(
    app: &ProviderApp,
    client: &ClientBinding,
    request: &AuthorizationRequest,
    oauth: &OAuthProfile,
) -> Result<(), ProfileSourceError> {
    let discovered = matches!(oauth.endpoints, Some(o_auth_profile::Endpoints::Discovered(_)));
    let pin = request
        .discovery
        .as_option()
        .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option());
    match (&client.discovery_snapshot_digest, pin) {
        (Some(client_digest), Some(pin)) => {
            if client_digest != pin {
                return Err(ProfileSourceError::Invalid);
            }
            verify_app_discovery(app, client_digest, request)
        }
        (Some(client_digest), None) => verify_app_discovery(app, client_digest, request),
        (None, Some(_)) => Err(ProfileSourceError::Invalid),
        (None, None) => {
            if discovered || app.discovery.is_set() {
                return Err(ProfileSourceError::Invalid);
            }
            Ok(())
        }
    }
}

fn verify_app_discovery(
    app: &ProviderApp,
    client_digest: &Digest,
    request: &AuthorizationRequest,
) -> Result<(), ProfileSourceError> {
    let discovery = app.discovery.as_option().ok_or(ProfileSourceError::Invalid)?;
    let snapshot = discovery.snapshot.as_option().ok_or(ProfileSourceError::Invalid)?;
    if snapshot.digest.as_option() != Some(client_digest)
        || snapshot.issuer.as_option() != request.expected_issuer.as_option()
    {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(())
}

fn verify_scopes(
    oauth: &OAuthProfile,
    client: &ClientBinding,
    request: &AuthorizationRequest,
) -> Result<(), ProfileSourceError> {
    let normalization = oauth
        .scope_normalization
        .as_known()
        .ok_or(ProfileSourceError::Invalid)?;
    let authority = request.authority.as_option().ok_or(ProfileSourceError::Invalid)?;
    let release_required = scope_set(&oauth.required_scopes, normalization)?;
    let release_optional = scope_set(&oauth.optional_scopes, normalization)?;
    if !release_required.is_disjoint(&release_optional) {
        return Err(ProfileSourceError::Invalid);
    }
    let required = scope_set(&authority.required_scopes, normalization)?;
    let optional = scope_set(&authority.optional_scopes, normalization)?;
    if required != release_required || !optional.is_subset(&release_optional) || !required.is_disjoint(&optional) {
        return Err(ProfileSourceError::Invalid);
    }
    if !client.scope_ceiling.is_empty() {
        let ceiling = scope_set(&client.scope_ceiling, normalization)?;
        if !required.union(&optional).all(|scope| ceiling.contains(scope)) {
            return Err(ProfileSourceError::Invalid);
        }
    }
    Ok(())
}

fn scope_set(
    scopes: &[ProviderScope],
    normalization: ScopeNormalization,
) -> Result<BTreeSet<String>, ProfileSourceError> {
    let mut values = BTreeSet::new();
    for scope in scopes {
        if !is_scope_token(&scope.value) {
            return Err(ProfileSourceError::Invalid);
        }
        let normalized = match normalization {
            ScopeNormalization::Exact => scope.value.clone(),
            ScopeNormalization::AsciiCaseInsensitive => scope.value.to_ascii_lowercase(),
            _ => return Err(ProfileSourceError::Invalid),
        };
        if !values.insert(normalized) {
            return Err(ProfileSourceError::Invalid);
        }
    }
    Ok(values)
}

fn is_scope_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| matches!(byte, b'!' | b'#'..=b'[' | b']'..=b'~'))
}

fn require_endpoint_host(endpoint: &TokenEndpoint, hosts: &[EgressHost]) -> Result<(), ProfileSourceError> {
    let port = endpoint
        .as_url()
        .port_or_known_default()
        .ok_or(ProfileSourceError::Invalid)?;
    let host = endpoint.host();
    if host.is_empty()
        || !hosts
            .iter()
            .any(|candidate| candidate.host == host && candidate.port == u32::from(port))
    {
        return Err(ProfileSourceError::Invalid);
    }
    Ok(())
}

fn fixed_parameters(oauth: &OAuthProfile) -> Result<Vec<(String, String)>, ProfileSourceError> {
    let Some(parameters) = oauth.request_parameters.as_option() else {
        return Ok(Vec::new());
    };
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for parameter in &parameters.code_exchange {
        if !valid_fixed_parameter_key(&parameter.key)
            || parameter.value.len() > 1024
            || parameter.value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
            || !seen.insert(parameter.key.clone())
        {
            return Err(ProfileSourceError::Invalid);
        }
        result.push((parameter.key.clone(), parameter.value.clone()));
    }
    Ok(result)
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

fn matches_client_authentication(
    authentication: &ClientAuthentication,
    client_id: &str,
    method: ClientAuthenticationMethod,
) -> bool {
    match (method, authentication) {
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
        (ClientAuthenticationMethod::None, ClientAuthentication::None { client_id: actual }) => {
            actual.as_deref() == Some(client_id)
        }
        _ => false,
    }
}

fn map_context(error: CodeExchangeAuthenticationContextError) -> ProfileSourceError {
    match error {
        CodeExchangeAuthenticationContextError::Unavailable => ProfileSourceError::Unavailable,
        CodeExchangeAuthenticationContextError::Denied | CodeExchangeAuthenticationContextError::Invalid => {
            ProfileSourceError::Invalid
        }
    }
}

fn map_client_authentication(error: RefreshProfileError) -> ProfileSourceError {
    match error {
        RefreshProfileError::Unavailable => ProfileSourceError::Unavailable,
        RefreshProfileError::Denied | RefreshProfileError::Invalid => ProfileSourceError::Invalid,
    }
}

fn map_discovery(error: RefreshProfileError) -> ProfileSourceError {
    map_client_authentication(error)
}

fn is_printable_ascii(value: &str) -> bool {
    value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

fn authority_host(url: &url::Url) -> Option<String> {
    let host = match url.host()? {
        url::Host::Ipv4(address) => address.to_string(),
        url::Host::Ipv6(address) => format!("[{address}]"),
        url::Host::Domain(domain) => domain.to_owned(),
    };
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

#[cfg(test)]
mod tests;
