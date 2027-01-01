use std::future::Future;

use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{ConnectorReleaseRef, ProviderAppRef};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::v1alpha1::AuthorizationRequest;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorReleaseStanding, OAuthProfile, PkceRequirement, ScopeOmission, o_auth_profile,
};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;

use crate::authorization_code_custody::{CodeExchangeProfileSource, ProfileSourceError, ReviewedCodeExchangeProfile};
use crate::broker::admission::{AdmissionError, ConnectionHistory};
use crate::broker::ports::KeyPolicyRequest;
use crate::broker_material::{
    ClientAuthenticationRequest, ClientAuthenticationSource, DiscoveredOAuthEndpointSource, PinnedDiscoveryEndpoints,
    RefreshAppSource,
};
use crate::provider_grants::{ClientAuthentication, OAuthResponseSpec, TokenEndpoint};

use super::credentials::{browser_client, matches_client_authentication};
use crate::TenantAccount;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeExchangeAuthenticationContextError {
    Denied,
    Unavailable,
    Invalid,
}

/// Supplies the trusted per-operation context that the auth-code custody
/// request does not currently carry. It must come from the admitted exchange
/// operation, never from provider or callback input.
pub trait CodeExchangeAuthenticationContextSource: Send + Sync {
    fn key_policy(
        &self,
        tenant: &TenantAccount,
        connector_release: &ConnectorReleaseRef,
        provider_app: &ProviderAppRef,
        request: &AuthorizationRequest,
    ) -> impl Future<Output = Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError>> + Send;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableCodeExchangeAuthenticationContext;

impl CodeExchangeAuthenticationContextSource for UnavailableCodeExchangeAuthenticationContext {
    async fn key_policy(
        &self,
        _tenant: &TenantAccount,
        _connector_release: &ConnectorReleaseRef,
        _provider_app: &ProviderAppRef,
        _request: &AuthorizationRequest,
    ) -> Result<KeyPolicyRequest, CodeExchangeAuthenticationContextError> {
        Err(CodeExchangeAuthenticationContextError::Unavailable)
    }
}

/// Production code-exchange profile resolution for a reviewed ProviderApp.
/// The auth-code custody worker remains unchanged; this adapter supplies its
/// `CodeExchangeProfileSource` port.
pub struct ProviderAppCodeExchangeProfiles<H, A, M, X, D = PinnedDiscoveryEndpoints> {
    releases: H,
    apps: A,
    client_authentication: M,
    contexts: X,
    discovered_endpoints: D,
}

impl<H, A, M, X> ProviderAppCodeExchangeProfiles<H, A, M, X, PinnedDiscoveryEndpoints> {
    pub fn new(releases: H, apps: A, client_authentication: M, contexts: X) -> Self {
        Self {
            releases,
            apps,
            client_authentication,
            contexts,
            discovered_endpoints: PinnedDiscoveryEndpoints,
        }
    }
}

impl<H, A, M, X, D> ProviderAppCodeExchangeProfiles<H, A, M, X, D> {
    pub fn with_discovered_endpoints(
        releases: H,
        apps: A,
        client_authentication: M,
        contexts: X,
        discovered_endpoints: D,
    ) -> Self {
        Self {
            releases,
            apps,
            client_authentication,
            contexts,
            discovered_endpoints,
        }
    }
}

impl<H, A, M, X, D> CodeExchangeProfileSource for ProviderAppCodeExchangeProfiles<H, A, M, X, D>
where
    H: ConnectionHistory,
    A: RefreshAppSource,
    M: ClientAuthenticationSource,
    X: CodeExchangeAuthenticationContextSource,
    D: DiscoveredOAuthEndpointSource,
{
    async fn profile(
        &self,
        tenant: &TenantAccount,
        connector_release: &ConnectorReleaseRef,
        provider_app: &ProviderAppRef,
        request: &AuthorizationRequest,
    ) -> Result<ReviewedCodeExchangeProfile, ProfileSourceError> {
        let release = self.releases.release(connector_release).await.map_err(map_admission)?;
        if release.release_ref != *connector_release
            || release.stream_revision == 0
            || !matches!(
                release.standing,
                ConnectorReleaseStanding::Published | ConnectorReleaseStanding::Deprecated
            )
        {
            return Err(ProfileSourceError::Invalid);
        }
        let definition = &release.definition;
        let method = if request.resource.is_set() {
            AuthenticationMethod::McpOauth
        } else {
            AuthenticationMethod::OauthAuthorizationCode
        };
        if !definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
        {
            return Err(ProfileSourceError::Invalid);
        }
        let oauth = definition.oauth.as_option().ok_or(ProfileSourceError::Invalid)?;
        let app = self.apps.app(provider_app).await.map_err(map_profile)?;
        if app.app_ref != *provider_app
            || app.stream_revision == 0
            || app.lifecycle != ProviderAppLifecycle::Active
            || app.issuer.value.is_empty()
        {
            return Err(ProfileSourceError::Invalid);
        }
        let expected_issuer = request.expected_issuer.as_option().ok_or(ProfileSourceError::Invalid)?;
        if expected_issuer.value != app.issuer.value {
            return Err(ProfileSourceError::Invalid);
        }
        let client = browser_client(&app).map_err(map_profile)?;
        if client.issuer != app.issuer.value
            || !oauth
                .client_authentication_methods
                .iter()
                .any(|candidate| candidate.as_known() == Some(client.method))
        {
            return Err(ProfileSourceError::Invalid);
        }

        let token_endpoint = self
            .token_endpoint(oauth, &app, &client, request, &definition.egress_hosts)
            .await?;
        let scope_omission = oauth.scope_omission.as_known().ok_or(ProfileSourceError::Invalid)?;
        if scope_omission == ScopeOmission::Unspecified {
            return Err(ProfileSourceError::Invalid);
        }
        let pkce = oauth.pkce.as_known().ok_or(ProfileSourceError::Invalid)?;
        if pkce == PkceRequirement::Unspecified {
            return Err(ProfileSourceError::Invalid);
        }
        let response = OAuthResponseSpec::from_profile(oauth).map_err(|_| ProfileSourceError::Invalid)?;
        let fixed_parameters = fixed_parameters(oauth)?;
        let refresh_optional = oauth
            .refresh
            .as_option()
            .is_some_and(|refresh| refresh.refresh_optional);

        let client_authentication = match &client.credential {
            None => ClientAuthentication::None {
                client_id: Some(client.client_id.clone()),
            },
            Some((credential_ref, credential_kind)) => {
                let context = self
                    .contexts
                    .key_policy(tenant, connector_release, provider_app, request)
                    .await
                    .map_err(map_context)?;
                self.client_authentication
                    .authenticate(&ClientAuthenticationRequest {
                        app_ref: provider_app.clone(),
                        client_id: client.client_id.clone(),
                        method: client.method,
                        credential_ref: credential_ref.clone(),
                        credential_kind: *credential_kind,
                        token_endpoint: token_endpoint.clone(),
                        issuer: app.issuer.value.clone(),
                        key_policy: context,
                    })
                    .await
                    .map_err(map_profile)?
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
            issuer: app.issuer.value,
            scope_omission,
            pkce,
            refresh_optional,
        })
    }
}

impl<H, A, M, X, D> ProviderAppCodeExchangeProfiles<H, A, M, X, D>
where
    D: DiscoveredOAuthEndpointSource,
{
    async fn token_endpoint(
        &self,
        oauth: &OAuthProfile,
        app: &crate::broker_material::RefreshAppFacts,
        client: &super::credentials::ExpectedClient,
        request: &AuthorizationRequest,
        egress_hosts: &[EgressHost],
    ) -> Result<TokenEndpoint, ProfileSourceError> {
        match oauth.endpoints.as_ref() {
            Some(o_auth_profile::Endpoints::Declared(endpoints)) => {
                if app.discovery.is_some() || client.discovery_digest.is_some() || request.discovery.is_set() {
                    return Err(ProfileSourceError::Invalid);
                }
                let issuer = endpoints.issuer.as_option().ok_or(ProfileSourceError::Invalid)?;
                if issuer.value != app.issuer.value {
                    return Err(ProfileSourceError::Invalid);
                }
                let endpoint = TokenEndpoint::from_declared(endpoints).map_err(|_| ProfileSourceError::Invalid)?;
                require_endpoint_host(&endpoint, egress_hosts)?;
                Ok(endpoint)
            }
            Some(o_auth_profile::Endpoints::Discovered(_)) => {
                let discovery = app.discovery.as_ref().ok_or(ProfileSourceError::Invalid)?;
                let snapshot = discovery.snapshot.as_option().ok_or(ProfileSourceError::Invalid)?;
                let snapshot_digest = snapshot.digest.as_option().ok_or(ProfileSourceError::Invalid)?;
                let request_pin = request.discovery.as_option().ok_or(ProfileSourceError::Invalid)?;
                if client.discovery_digest.as_ref() != Some(snapshot_digest)
                    || request_pin.authorization_server_metadata_digest.as_option() != Some(snapshot_digest)
                {
                    return Err(ProfileSourceError::Invalid);
                }
                if request.resource.is_set() && request_pin.protected_resource_metadata_digest.as_option().is_none() {
                    return Err(ProfileSourceError::Invalid);
                }
                let discovered = self.discovered_endpoints.endpoints(app).await.map_err(map_profile)?;
                if discovered.issuer != app.issuer.value || discovered.token_endpoint.is_empty() {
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
    let mut seen = std::collections::BTreeSet::new();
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

fn map_admission(error: AdmissionError) -> ProfileSourceError {
    match error {
        AdmissionError::Unavailable | AdmissionError::Stale => ProfileSourceError::Unavailable,
        AdmissionError::Denied(_) => ProfileSourceError::Invalid,
    }
}

fn map_profile(error: crate::broker_material::RefreshProfileError) -> ProfileSourceError {
    match error {
        crate::broker_material::RefreshProfileError::Unavailable => ProfileSourceError::Unavailable,
        crate::broker_material::RefreshProfileError::Denied | crate::broker_material::RefreshProfileError::Invalid => {
            ProfileSourceError::Invalid
        }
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
