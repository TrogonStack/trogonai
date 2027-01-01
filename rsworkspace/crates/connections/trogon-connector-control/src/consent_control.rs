//! Adapter from native control routes to the authorization_attempts consent
//! service. Trusted resolution stays behind `ConsentResolver`; this module
//! only maps transport context and responses.

pub mod browser;

use std::collections::BTreeSet;

use async_trait::async_trait;
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1 as connections_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps_v1;
use trogonai_connections_proto::resources::v1alpha1 as resources_v1;

use crate::admin::{AdminContext, AdminNamespace, AdminStore};
use crate::authorization_attempts::{
    BrowserProof, ConsentAction, ConsentAuthorizer, ConsentConnection, ConsentContext, ConsentCustody,
    ConsentMutationStore, ConsentRedirect, ConsentService, ConsentStore, ResolvedReconnect, ResolvedStartConnect,
};
use crate::connection_control::{ConnectionConsentApi, ConnectionControlError};
use crate::consent_redirect::{AuthorizationMetadata, AuthorizationMetadataSource, Environment, parse_url};

#[async_trait]
pub trait ConsentResolver: Send + Sync {
    async fn resolve_start(
        &self,
        context: &AdminContext,
        request: &control_v1::StartConnectRequest,
    ) -> Result<ResolvedStartConnect, ConnectionControlError>;

    async fn resolve_reconnect(
        &self,
        context: &AdminContext,
        request: &control_v1::ReconnectRequest,
    ) -> Result<ResolvedReconnect, ConnectionControlError>;
}

pub struct ConsentControl<S, C, M, A, R, Res> {
    service: ConsentService<S, C, M, A, R>,
    resolver: Res,
}

impl<S, C, M, A, R, Res> ConsentControl<S, C, M, A, R, Res>
where
    S: ConsentStore + Send + Sync,
    C: ConsentCustody + Send + Sync,
    M: ConsentMutationStore + Send + Sync,
    A: ConsentAuthorizer + Send + Sync,
    R: ConsentRedirect + Send + Sync,
    Res: ConsentResolver,
{
    pub fn new(store: S, custody: C, mutations: M, authorizer: A, redirects: R, resolver: Res) -> Self {
        Self {
            service: ConsentService::new(store, custody, mutations, authorizer, redirects),
            resolver,
        }
    }

    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.service = self.service.with_clock(clock);
        self
    }
}

fn consent_context(context: &AdminContext) -> ConsentContext {
    let tenant = match &context.namespace {
        AdminNamespace::Platform => "platform".to_owned(),
        AdminNamespace::Tenant(tenant) => tenant.clone(),
    };
    ConsentContext {
        tenant,
        principal: context.principal.clone(),
    }
}

#[async_trait]
impl<S, C, M, A, R, Res> ConnectionConsentApi for ConsentControl<S, C, M, A, R, Res>
where
    S: ConsentStore + Send + Sync,
    C: ConsentCustody + Send + Sync,
    M: ConsentMutationStore + Send + Sync,
    A: ConsentAuthorizer + Send + Sync,
    R: ConsentRedirect + Send + Sync,
    Res: ConsentResolver,
{
    async fn start_connect(
        &self,
        context: AdminContext,
        request: control_v1::StartConnectRequest,
    ) -> Result<control_v1::StartConnectResponse, ConnectionControlError> {
        let resolved = self.resolver.resolve_start(&context, &request).await?;
        let outcome = self
            .service
            .start_connect(&consent_context(&context), request, resolved)
            .await?;
        Ok(control_v1::StartConnectResponse {
            consent: outcome.consent.into(),
        })
    }

    async fn reconnect(
        &self,
        context: AdminContext,
        request: control_v1::ReconnectRequest,
    ) -> Result<control_v1::ReconnectResponse, ConnectionControlError> {
        let resolved = self.resolver.resolve_reconnect(&context, &request).await?;
        let outcome = self
            .service
            .reconnect(&consent_context(&context), request, resolved)
            .await?;
        Ok(control_v1::ReconnectResponse {
            consent: outcome.consent.into(),
        })
    }

    async fn cancel_connect(
        &self,
        context: AdminContext,
        request: control_v1::CancelConnectRequest,
    ) -> Result<control_v1::CancelConnectResponse, ConnectionControlError> {
        let outcome = self.service.cancel_connect(&consent_context(&context), request).await?;
        Ok(outcome.response)
    }

    async fn get_consent_receipt(
        &self,
        context: AdminContext,
        request: control_v1::GetControlRequestRequest,
    ) -> Result<control_v1::GetControlRequestResponse, ConnectionControlError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| ConnectionControlError::InvalidArgument("parent is required".to_owned()))?;
        let request_id = request
            .request_id
            .as_option()
            .cloned()
            .filter(|id| !id.value.is_empty())
            .ok_or_else(|| ConnectionControlError::InvalidArgument("request_id is required".to_owned()))?;
        let action = match request.action.as_known() {
            Some(control_v1::ControlAction::StartConnect) => ConsentAction::StartConnect,
            Some(control_v1::ControlAction::Reconnect) => ConsentAction::Reconnect,
            Some(control_v1::ControlAction::CancelConnect) => ConsentAction::CancelConnect,
            _ => return Err(ConnectionControlError::ResourceNotAvailable),
        };
        let receipt = self
            .service
            .get_consent_receipt(&consent_context(&context), action, &parent, &request_id.value)
            .await?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        Ok(control_v1::GetControlRequestResponse {
            receipt: receipt.into(),
        })
    }
}

/// Authoritative session and project context for one consent request.
///
/// The gateway and operator-authority tracks produce this from the verified
/// session and live project facts. The resolver never accepts a principal or
/// project from request input.
#[derive(Clone, Debug, PartialEq)]
pub struct TrustedConsentContext {
    pub tenant_account_id: String,
    pub principal_id: String,
    pub project: types::ProjectResourceParent,
    pub browser: BrowserProof,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsentTrustError {
    #[error("permission denied")]
    Denied,
    #[error("trusted consent context is unavailable: {0}")]
    Unavailable(String),
}

/// Establishes the session and project authority for a consent request.
#[async_trait]
pub trait ConsentTrustContext: Send + Sync {
    async fn establish(
        &self,
        context: &AdminContext,
        requested_project: &types::ProjectResourceParent,
    ) -> Result<TrustedConsentContext, ConsentTrustError>;

    /// Browser clients bind consent to the complete authenticated operation.
    async fn establish_request(
        &self,
        context: &AdminContext,
        requested_project: &types::ProjectResourceParent,
        _request: browser::BrowserMutation<'_>,
    ) -> Result<TrustedConsentContext, ConsentTrustError> {
        self.establish(context, requested_project).await
    }

    fn requires_person_owner(&self) -> bool {
        false
    }
}

/// Fixed trusted context for a composition root that resolves it at startup.
#[derive(Clone, Debug)]
pub struct StaticConsentTrust {
    context: TrustedConsentContext,
}

impl StaticConsentTrust {
    pub fn new(context: TrustedConsentContext) -> Self {
        Self { context }
    }
}

#[async_trait]
impl ConsentTrustContext for StaticConsentTrust {
    async fn establish(
        &self,
        _context: &AdminContext,
        _requested_project: &types::ProjectResourceParent,
    ) -> Result<TrustedConsentContext, ConsentTrustError> {
        Ok(self.context.clone())
    }
}

/// Read-only release and ProviderApp authority used by trusted resolution.
#[async_trait]
pub trait ConsentCatalogSource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error>;

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error>;

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error>;
}

#[async_trait]
impl<T> ConsentCatalogSource for T
where
    T: AdminStore + Send + Sync,
{
    type Error = T::Error;

    async fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        AdminStore::load_release(self, parent, release_id).await
    }

    async fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        AdminStore::load_app(self, parent, app_id).await
    }

    async fn list_apps(
        &self,
        parent: &types::ProviderAppParent,
        page_size: u32,
        page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        AdminStore::list_apps(self, parent, page_size, page_token).await
    }
}

/// Authoritative Connection read used by reconnect resolution.
#[async_trait]
pub trait ConsentConnectionSource: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error>;
}

#[async_trait]
impl<T> ConsentConnectionSource for T
where
    T: ConsentConnection + Send + Sync,
{
    type Error = T::Error;

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        ConsentConnection::load_connection(self, parent, connection_id).await
    }
}

/// Production `ConsentResolver` backed by authoritative session, project,
/// release/app, connection, and environment callback sources.
pub struct TrustedConsentResolver<C, K, T, M> {
    catalog: C,
    connections: K,
    trust: T,
    metadata: M,
}

impl<C, K, T, M> TrustedConsentResolver<C, K, T, M> {
    pub fn new(catalog: C, connections: K, trust: T, metadata: M) -> Self {
        Self {
            catalog,
            connections,
            trust,
            metadata,
        }
    }
}

fn invalid(message: &str) -> ConnectionControlError {
    ConnectionControlError::InvalidArgument(message.to_owned())
}

fn unavailable(error: impl std::fmt::Display) -> ConnectionControlError {
    ConnectionControlError::Unavailable(error.to_string())
}

fn release_issuer(release: &ConnectorRelease) -> Option<&types::Issuer> {
    let definition = release.definition.as_option()?;
    let oauth = definition.oauth.as_option()?;
    match oauth.endpoints.as_ref()? {
        catalog_v1::o_auth_profile::Endpoints::Declared(endpoints) => endpoints.issuer.as_option(),
        _ => None,
    }
}

fn own_grant_role(definition: &catalog_v1::ConnectorDefinition) -> Option<types::CredentialRoleName> {
    let profile = definition.user_exchange.as_option()?;
    match profile.subject_source.as_ref()? {
        catalog_v1::user_exchange_profile::SubjectSource::OwnGrantRole(role) => Some((**role).clone()),
        _ => None,
    }
}

fn own_grant_actor_required(definition: &catalog_v1::ConnectorDefinition) -> bool {
    let Some(profile) = definition.user_exchange.as_option() else {
        return false;
    };
    match profile.protocol.as_ref() {
        Some(catalog_v1::user_exchange_profile::Protocol::TokenExchange(grant)) => grant.actor.is_set(),
        _ => false,
    }
}

fn scope_set(
    scopes: &[types::ProviderScope],
    normalization: catalog_v1::ScopeNormalization,
) -> Result<BTreeSet<String>, ConnectionControlError> {
    let mut values = BTreeSet::new();
    for scope in scopes {
        if scope.value.is_empty()
            || !scope
                .value
                .bytes()
                .all(|byte| matches!(byte, b'!' | b'#'..=b'[' | b']'..=b'~'))
        {
            return Err(ConnectionControlError::ScopeNotAllowed);
        }
        let normalized = match normalization {
            catalog_v1::ScopeNormalization::Exact => scope.value.clone(),
            catalog_v1::ScopeNormalization::AsciiCaseInsensitive => scope.value.to_ascii_lowercase(),
            _ => return Err(ConnectionControlError::UnsupportedMethod),
        };
        if !values.insert(normalized) {
            return Err(ConnectionControlError::ScopeNotAllowed);
        }
    }
    Ok(values)
}

fn verify_snapshot(
    snapshot: &types::DiscoverySnapshot,
    issuer: Option<&types::Issuer>,
) -> Result<(), ConnectionControlError> {
    let digest = snapshot
        .digest
        .as_option()
        .ok_or(ConnectionControlError::ResourceNotAvailable)?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || snapshot.metadata.is_empty()
        || snapshot.metadata.len() > 64 * 1024
        || Sha256::digest(&snapshot.metadata).as_slice() != digest.value.as_slice()
        || snapshot.issuer.as_option() != issuer
        || snapshot
            .specification_revision
            .as_option()
            .is_none_or(|revision| revision.value.is_empty())
    {
        return Err(ConnectionControlError::ResourceNotAvailable);
    }
    Ok(())
}

fn verified_definition<'a>(
    release: &'a ConnectorRelease,
    reference: &types::ConnectorReleaseRef,
    reconnect: bool,
) -> Result<&'a catalog_v1::ConnectorDefinition, ConnectionControlError> {
    match release.standing.as_known() {
        Some(catalog_v1::ConnectorReleaseStanding::Published) => {}
        Some(catalog_v1::ConnectorReleaseStanding::Deprecated) if reconnect => {}
        _ => return Err(ConnectionControlError::ResourceNotAvailable),
    }
    let digest = reference
        .definition_digest
        .as_option()
        .ok_or(ConnectionControlError::ResourceNotAvailable)?;
    if release.release_id.as_option() != reference.release_id.as_option()
        || release.resource_parent.as_option() != reference.resource_parent.as_option()
        || release.definition_digest.as_option() != reference.definition_digest.as_option()
        || digest.algorithm != "sha256"
        || digest.value.len() != 32
        || release.definition_bytes.is_empty()
        || Sha256::digest(&release.definition_bytes).as_slice() != digest.value.as_slice()
    {
        return Err(ConnectionControlError::ResourceNotAvailable);
    }
    let definition = release
        .definition
        .as_option()
        .ok_or(ConnectionControlError::ResourceNotAvailable)?;
    let decoded = catalog_v1::ConnectorDefinition::decode_from_slice(&release.definition_bytes)
        .map_err(|_| ConnectionControlError::ResourceNotAvailable)?;
    if &decoded != definition {
        return Err(ConnectionControlError::ResourceNotAvailable);
    }
    Ok(definition)
}

#[derive(Clone, Copy)]
enum ConsentClient<'a> {
    Oauth(&'a apps_v1::OAuthClientApp),
    MetadataDocument(&'a apps_v1::ClientIdMetadataDocumentApp),
    Dynamic(&'a apps_v1::DynamicClient),
}

impl<'a> ConsentClient<'a> {
    fn from_app(app: &'a ProviderApp) -> Option<Self> {
        match app.kind.as_option()?.kind.as_ref()? {
            apps_v1::provider_app_kind::Kind::OauthClient(client) => Some(Self::Oauth(client)),
            apps_v1::provider_app_kind::Kind::ClientIdMetadataDocument(client) => Some(Self::MetadataDocument(client)),
            apps_v1::provider_app_kind::Kind::DynamicClient(client) => Some(Self::Dynamic(client)),
            _ => None,
        }
    }

    fn issuer(self) -> Option<&'a types::Issuer> {
        match self {
            Self::Oauth(client) => client.issuer.as_option(),
            Self::MetadataDocument(client) => client.issuer.as_option(),
            Self::Dynamic(client) => client.issuer.as_option(),
        }
    }

    fn client_authentication_method(self) -> Option<types::ClientAuthenticationMethod> {
        match self {
            Self::Oauth(client) => client.client_authentication_method.as_known(),
            Self::MetadataDocument(client) => client.client_authentication_method.as_known(),
            Self::Dynamic(client) => client.client_authentication_method.as_known(),
        }
    }

    fn scope_ceiling(self) -> &'a [types::ProviderScope] {
        match self {
            Self::Oauth(client) => &client.scope_ceiling,
            Self::MetadataDocument(_) | Self::Dynamic(_) => &[],
        }
    }

    fn discovery_digest(self) -> Option<&'a types::Digest> {
        match self {
            Self::Oauth(client) => client.discovery_snapshot_digest.as_option(),
            Self::MetadataDocument(client) => client.discovery_snapshot_digest.as_option(),
            Self::Dynamic(client) => client.discovery_snapshot_digest.as_option(),
        }
    }

    fn callback_registered(self, callback_uri: &str, callback_host: &str) -> bool {
        match self {
            Self::Oauth(client) => {
                !client.redirect_uris.is_empty() && client.redirect_uris.iter().any(|uri| uri == callback_uri)
            }
            Self::Dynamic(client) => {
                !client.redirect_uris.is_empty() && client.redirect_uris.iter().any(|uri| uri == callback_uri)
            }
            Self::MetadataDocument(client) => parse_url(&client.document_url, false)
                .filter(|url| url.scheme == "https" && url.path.len() > 1)
                .is_some_and(|url| url.authority_host() == callback_host),
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct AuthorizationMetadataDocument {
    issuer: String,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

impl<C, K, T, M> TrustedConsentResolver<C, K, T, M>
where
    C: ConsentCatalogSource,
    K: ConsentConnectionSource,
    T: ConsentTrustContext,
    M: AuthorizationMetadataSource,
{
    fn verify_trust(
        context: &AdminContext,
        requested_project: &types::ProjectResourceParent,
        trusted: &TrustedConsentContext,
    ) -> Result<(), ConnectionControlError> {
        let tenant = match &context.namespace {
            AdminNamespace::Platform => "platform",
            AdminNamespace::Tenant(tenant) => tenant.as_str(),
        };
        if trusted.tenant_account_id != tenant
            || trusted.principal_id != context.principal
            || &trusted.project != requested_project
            || trusted.browser.state_nonce_id.value.is_empty()
            || trusted.browser.state_signing_version.value == 0
            || trusted.browser.browser_binding_digest.value.len() != 32
            || trusted.browser.initiator_binding.digest.len() != 32
        {
            return Err(ConnectionControlError::PermissionDenied);
        }
        Ok(())
    }

    async fn load_release(
        &self,
        reference: &types::ConnectorReleaseRef,
        reconnect: bool,
    ) -> Result<ConnectorRelease, ConnectionControlError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let release_id = reference
            .release_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let (release, _) = self
            .catalog
            .load_release(parent, &release_id.value)
            .await
            .map_err(unavailable)?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if release.release_id.as_option() != reference.release_id.as_option()
            || release.resource_parent.as_option() != reference.resource_parent.as_option()
            || release.definition_digest.as_option() != reference.definition_digest.as_option()
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        verified_definition(&release, reference, reconnect)?;
        Ok(release)
    }

    fn verify_app_common(
        app: &ProviderApp,
        reference: &types::ProviderAppRef,
        release: &ConnectorRelease,
        parent: &types::ProjectResourceParent,
    ) -> Result<(), ConnectionControlError> {
        let app_parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if app.provider_app_id.as_option() != reference.provider_app_id.as_option()
            || app.resource_parent.as_option() != Some(app_parent)
            || app.connector_id.as_option()
                != release
                    .resource_parent
                    .as_option()
                    .and_then(|parent| parent.connector_id.as_option())
            || app.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
            || app.lifecycle.as_known() != Some(apps_v1::ProviderAppLifecycle::Active)
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        match app_parent.scope.as_ref() {
            Some(types::provider_app_parent::Scope::Project(project)) if project.as_ref() == parent => {}
            Some(types::provider_app_parent::Scope::Platform(_)) => {}
            _ => return Err(ConnectionControlError::ResourceNotAvailable),
        }
        let origin = app
            .origin
            .as_known()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let platform_managed = origin == apps_v1::ProviderAppOrigin::PlatformManaged;
        if platform_managed != matches!(app_parent.scope, Some(types::provider_app_parent::Scope::Platform(_))) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        Ok(())
    }

    fn verify_consent_app(
        app: &ProviderApp,
        reference: &types::ProviderAppRef,
        release: &ConnectorRelease,
        parent: &types::ProjectResourceParent,
        metadata: &AuthorizationMetadata,
    ) -> Result<Environment, ConnectionControlError> {
        Self::verify_app_common(app, reference, release, parent)?;
        let definition = release
            .definition
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        let client = ConsentClient::from_app(app).ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let client_issuer = client.issuer().ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if app.issuer.as_option() != Some(client_issuer) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let method = client
            .client_authentication_method()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if !oauth
            .client_authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let environment =
            Environment::parse(metadata.clone()).map_err(|_| ConnectionControlError::ResourceNotAvailable)?;
        if !client.callback_registered(&environment.callback_uri, &environment.callback_host) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let discovered = matches!(
            oauth.endpoints,
            Some(catalog_v1::o_auth_profile::Endpoints::Discovered(_))
        );
        match (client.discovery_digest(), discovered) {
            (Some(client_digest), true) => {
                let discovery = app
                    .discovery
                    .as_option()
                    .ok_or(ConnectionControlError::ResourceNotAvailable)?;
                let snapshot = discovery
                    .snapshot
                    .as_option()
                    .ok_or(ConnectionControlError::ResourceNotAvailable)?;
                if snapshot.digest.as_option() != Some(client_digest) {
                    return Err(ConnectionControlError::ResourceNotAvailable);
                }
                verify_snapshot(snapshot, app.issuer.as_option())?;
            }
            (Some(_), false) | (None, true) => {
                return Err(ConnectionControlError::ResourceNotAvailable);
            }
            (None, false) => {
                if app.discovery.is_set() {
                    return Err(ConnectionControlError::ResourceNotAvailable);
                }
            }
        }
        if let Some(issuer) = release_issuer(release)
            && app.issuer.as_option() != Some(issuer)
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        Ok(environment)
    }

    async fn load_pinned_app(
        &self,
        parent: &types::ProjectResourceParent,
        release: &ConnectorRelease,
        reference: &types::ProviderAppRef,
    ) -> Result<(types::ProviderAppRef, ProviderApp), ConnectionControlError> {
        let app_parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let project_parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
        };
        let platform_parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Platform(Box::new(
                types::PlatformResourceParent {},
            ))),
        };
        if app_parent != &project_parent && app_parent != &platform_parent {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let app_id = reference
            .provider_app_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let (app, _) = self
            .catalog
            .load_app(app_parent, &app_id.value)
            .await
            .map_err(unavailable)?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        Self::verify_app_common(&app, reference, release, parent)?;
        Ok((reference.clone(), app))
    }

    async fn select_app(
        &self,
        parent: &types::ProjectResourceParent,
        release: &ConnectorRelease,
    ) -> Result<(types::ProviderAppRef, ProviderApp, AuthorizationMetadata), ConnectionControlError> {
        let project_parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(parent.clone()))),
        };
        let platform_parent = types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Platform(Box::new(
                types::PlatformResourceParent {},
            ))),
        };
        for candidate_parent in [&project_parent, &platform_parent] {
            let mut selected = None;
            let mut cursor = None;
            loop {
                let (page, next) = self
                    .catalog
                    .list_apps(candidate_parent, 200, cursor.as_deref())
                    .await
                    .map_err(unavailable)?;
                for resource in page {
                    let Some(name) = resource.resource.as_option() else {
                        continue;
                    };
                    let Some(app_id) = name.provider_app_id.as_option() else {
                        continue;
                    };
                    if name.resource_parent.as_option() != Some(candidate_parent) {
                        return Err(ConnectionControlError::ResourceNotAvailable);
                    }
                    let Some(app) = resource.state.as_option() else {
                        continue;
                    };
                    if app.provider_app_id.as_option() != Some(app_id)
                        || app.resource_parent.as_option() != Some(candidate_parent)
                    {
                        return Err(ConnectionControlError::ResourceNotAvailable);
                    }
                    let reference = types::ProviderAppRef {
                        provider_app_id: name.provider_app_id.clone(),
                        resource_parent: candidate_parent.clone().into(),
                    };
                    let Ok(metadata) = self.metadata.authorization_metadata(&reference).await else {
                        continue;
                    };
                    if Self::verify_consent_app(app, &reference, release, parent, &metadata).is_ok() {
                        if selected.is_some() {
                            return Err(ConnectionControlError::ResourceNotAvailable);
                        }
                        selected = Some((reference, app.clone(), metadata));
                    }
                }
                let Some(next) = next else {
                    break;
                };
                cursor = Some(next);
            }
            if let Some(selected) = selected {
                return Ok(selected);
            }
        }
        Err(ConnectionControlError::ResourceNotAvailable)
    }

    fn resolve_authority(
        definition: &catalog_v1::ConnectorDefinition,
        app: &ProviderApp,
        requested_optional: &[types::ProviderScope],
    ) -> Result<attempts_v1::RequestedAuthority, ConnectionControlError> {
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        let normalization = oauth
            .scope_normalization
            .as_known()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        let required = scope_set(&oauth.required_scopes, normalization)?;
        let release_optional = scope_set(&oauth.optional_scopes, normalization)?;
        let requested = scope_set(requested_optional, normalization)?;
        if !required.is_disjoint(&release_optional)
            || !requested.is_subset(&release_optional)
            || !required.is_disjoint(&requested)
        {
            return Err(ConnectionControlError::ScopeNotAllowed);
        }
        if let Some(client) = ConsentClient::from_app(app) {
            let ceiling = client.scope_ceiling();
            if !ceiling.is_empty() {
                let ceiling = scope_set(ceiling, normalization)?;
                if !required.union(&requested).all(|scope| ceiling.contains(scope)) {
                    return Err(ConnectionControlError::ScopeNotAllowed);
                }
            }
        }
        Ok(attempts_v1::RequestedAuthority {
            required_scopes: oauth.required_scopes.clone(),
            optional_scopes: requested_optional.to_vec(),
        })
    }

    fn resolve_discovery(
        definition: &catalog_v1::ConnectorDefinition,
        app: &ProviderApp,
    ) -> Result<(Option<attempts_v1::DiscoveryPin>, bool), ConnectionControlError> {
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        match oauth.endpoints.as_ref() {
            Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) => {
                if app.discovery.is_set() || endpoints.issuer.as_option() != app.issuer.as_option() {
                    return Err(ConnectionControlError::ResourceNotAvailable);
                }
                Ok((None, false))
            }
            Some(catalog_v1::o_auth_profile::Endpoints::Discovered(_)) => {
                let discovery = app
                    .discovery
                    .as_option()
                    .ok_or(ConnectionControlError::ResourceNotAvailable)?;
                let snapshot = discovery
                    .snapshot
                    .as_option()
                    .ok_or(ConnectionControlError::ResourceNotAvailable)?;
                verify_snapshot(snapshot, app.issuer.as_option())?;
                let document: AuthorizationMetadataDocument = serde_json::from_slice(&snapshot.metadata)
                    .map_err(|_| ConnectionControlError::ResourceNotAvailable)?;
                if document.issuer
                    != app
                        .issuer
                        .as_option()
                        .map(|issuer| issuer.value.as_str())
                        .unwrap_or_default()
                    || !document
                        .code_challenge_methods_supported
                        .iter()
                        .any(|method| method == "S256")
                {
                    return Err(ConnectionControlError::ResourceNotAvailable);
                }
                Ok((
                    Some(attempts_v1::DiscoveryPin {
                        authorization_server_metadata_digest: snapshot.digest.clone(),
                        protected_resource_metadata_digest: Default::default(),
                    }),
                    document.authorization_response_iss_parameter_supported,
                ))
            }
            None => Err(ConnectionControlError::UnsupportedMethod),
        }
    }

    fn require_method(
        definition: &catalog_v1::ConnectorDefinition,
        method: catalog_v1::AuthenticationMethod,
    ) -> Result<(), ConnectionControlError> {
        if definition
            .authentication_methods
            .iter()
            .any(|candidate| candidate.as_known() == Some(method))
        {
            return Ok(());
        }
        Err(ConnectionControlError::UnsupportedMethod)
    }

    fn requested_optional(
        method: &control_v1::connect_target::Method,
    ) -> Result<&[types::ProviderScope], ConnectionControlError> {
        match method {
            control_v1::connect_target::Method::Oauth(options) => Ok(&options.optional_scopes),
            control_v1::connect_target::Method::OwnGrantExchange(options) => Ok(&options.optional_scopes),
            control_v1::connect_target::Method::Mcp(_) => Err(ConnectionControlError::UnsupportedMethod),
        }
    }
}

impl<C, K, T, M> TrustedConsentResolver<C, K, T, M>
where
    C: ConsentCatalogSource,
    K: ConsentConnectionSource,
    T: ConsentTrustContext,
    M: AuthorizationMetadataSource,
{
    fn reconnect_authority(
        definition: &catalog_v1::ConnectorDefinition,
        app: &ProviderApp,
        configuration: &connections_v1::ConnectionConfiguration,
        request: &control_v1::ReconnectRequest,
    ) -> Result<attempts_v1::RequestedAuthority, ConnectionControlError> {
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        let normalization = oauth
            .scope_normalization
            .as_known()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        let required = scope_set(&oauth.required_scopes, normalization)?;
        let release_optional = scope_set(&oauth.optional_scopes, normalization)?;
        let requested = scope_set(&configuration.requested_scopes, normalization)?;
        let additional = scope_set(&request.additional_scopes, normalization)?;
        let union = requested.union(&additional).cloned().collect::<BTreeSet<_>>();
        if !required.is_subset(&union)
            || !union
                .difference(&required)
                .all(|scope| release_optional.contains(scope))
        {
            return Err(ConnectionControlError::ScopeNotAllowed);
        }
        let mut raw = configuration
            .requested_scopes
            .iter()
            .chain(request.additional_scopes.iter())
            .map(|scope| scope.value.clone())
            .collect::<Vec<_>>();
        raw.sort();
        raw.dedup();
        let required_raw = oauth
            .required_scopes
            .iter()
            .map(|scope| scope.value.clone())
            .collect::<BTreeSet<_>>();
        let optional = raw
            .into_iter()
            .filter(|scope| !required_raw.contains(scope))
            .map(|value| types::ProviderScope { value })
            .collect::<Vec<_>>();
        if let Some(client) = ConsentClient::from_app(app) {
            let ceiling = client.scope_ceiling();
            if !ceiling.is_empty() {
                let ceiling = scope_set(ceiling, normalization)?;
                if !required.union(&union).all(|scope| ceiling.contains(scope)) {
                    return Err(ConnectionControlError::ScopeNotAllowed);
                }
            }
        }
        Ok(attempts_v1::RequestedAuthority {
            required_scopes: oauth.required_scopes.clone(),
            optional_scopes: optional,
        })
    }

    fn reconnect_discovery(
        definition: &catalog_v1::ConnectorDefinition,
        app: &ProviderApp,
        connection: &Connection,
        mcp: bool,
    ) -> Result<(Option<attempts_v1::DiscoveryPin>, bool), ConnectionControlError> {
        let (mut pin, response_issuer_required) = Self::resolve_discovery(definition, app)?;
        if !mcp {
            return Ok((pin, response_issuer_required));
        }
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConnectionControlError::UnsupportedMethod)?;
        if !matches!(
            oauth.endpoints,
            Some(catalog_v1::o_auth_profile::Endpoints::Discovered(_))
        ) {
            return Err(ConnectionControlError::UnsupportedMethod);
        }
        let resource = connection
            .mcp_protected_resource
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let snapshot = resource
            .snapshot
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        verify_snapshot(snapshot, app.issuer.as_option())?;
        let pin = pin.get_or_insert_with(attempts_v1::DiscoveryPin::default);
        pin.protected_resource_metadata_digest = snapshot.digest.clone();
        Ok((Some(pin.clone()), response_issuer_required))
    }
}

#[async_trait]
impl<C, K, T, M> ConsentResolver for TrustedConsentResolver<C, K, T, M>
where
    C: ConsentCatalogSource,
    K: ConsentConnectionSource,
    T: ConsentTrustContext,
    M: AuthorizationMetadataSource + Send + Sync,
{
    async fn resolve_start(
        &self,
        context: &AdminContext,
        request: &control_v1::StartConnectRequest,
    ) -> Result<ResolvedStartConnect, ConnectionControlError> {
        let parent = request
            .parent
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("parent is required"))?;
        let owner = request
            .owner
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("owner is required"))?;
        let target = request
            .target
            .as_option()
            .ok_or_else(|| invalid("target is required"))?;
        let method = target.method.as_ref().ok_or_else(|| invalid("method is required"))?;
        let trusted = self
            .trust
            .establish_request(context, &parent, browser::BrowserMutation::Connect(request))
            .await
            .map_err(|error| match error {
                ConsentTrustError::Denied => ConnectionControlError::PermissionDenied,
                ConsentTrustError::Unavailable(message) => ConnectionControlError::Unavailable(message),
            })?;
        Self::verify_trust(context, &parent, &trusted)?;
        let release_reference = target
            .connector_release
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("connector release is required"))?;
        let release = self.load_release(&release_reference, false).await?;
        let definition = verified_definition(&release, &release_reference, false)?;

        let (app_reference, app, metadata) = match method {
            control_v1::connect_target::Method::Oauth(_) => {
                Self::require_method(definition, catalog_v1::AuthenticationMethod::OauthAuthorizationCode)?;
                self.select_app(&parent, &release).await?
            }
            control_v1::connect_target::Method::Mcp(_) => {
                return Err(ConnectionControlError::UnsupportedMethod);
            }
            control_v1::connect_target::Method::OwnGrantExchange(options) => {
                Self::require_method(definition, catalog_v1::AuthenticationMethod::OauthAuthorizationCode)?;
                Self::require_method(definition, catalog_v1::AuthenticationMethod::UserExchange)?;
                if own_grant_role(definition).is_none() {
                    return Err(ConnectionControlError::UnsupportedMethod);
                }
                let requested_app = options
                    .apps
                    .as_option()
                    .and_then(|apps| apps.requester.as_option())
                    .cloned();
                let (app_reference, app) = match requested_app {
                    Some(reference) => self.load_pinned_app(&parent, &release, &reference).await?,
                    None => {
                        let (reference, app, _) = self.select_app(&parent, &release).await?;
                        (reference, app)
                    }
                };
                let metadata = self
                    .metadata
                    .authorization_metadata(&app_reference)
                    .await
                    .map_err(unavailable)?;
                Self::verify_consent_app(&app, &app_reference, &release, &parent, &metadata)?;
                (app_reference, app, metadata)
            }
        };
        let environment = Self::verify_consent_app(&app, &app_reference, &release, &parent, &metadata)?;
        let authority = Self::resolve_authority(definition, &app, Self::requested_optional(method)?)?;
        let (discovery, response_issuer_required) = Self::resolve_discovery(definition, &app)?;
        let expected_issuer = app
            .issuer
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let own_grant = match method {
            control_v1::connect_target::Method::OwnGrantExchange(options) => {
                let actor = options
                    .apps
                    .as_option()
                    .and_then(|apps| apps.actor.as_option())
                    .cloned();
                let actor_app_ref = match actor {
                    Some(reference) => Some(self.load_pinned_app(&parent, &release, &reference).await?.0),
                    None if own_grant_actor_required(definition) => {
                        return Err(ConnectionControlError::UnsupportedMethod);
                    }
                    None => None,
                };
                Some(attempts_v1::OwnGrantAuthorization {
                    source_role: own_grant_role(definition)
                        .ok_or(ConnectionControlError::UnsupportedMethod)?
                        .into(),
                    actor_app_ref: actor_app_ref.into(),
                })
            }
            _ => None,
        };
        Ok(ResolvedStartConnect {
            owner,
            release: release_reference,
            app: app_reference,
            authority,
            redirect_uri: attempts_v1::RedirectUri {
                value: environment.callback_uri,
            },
            expected_issuer,
            response_issuer_required,
            discovery,
            resource: None,
            own_grant,
            browser: trusted.browser,
        })
    }

    async fn resolve_reconnect(
        &self,
        context: &AdminContext,
        request: &control_v1::ReconnectRequest,
    ) -> Result<ResolvedReconnect, ConnectionControlError> {
        let resource = request
            .resource
            .as_option()
            .ok_or_else(|| invalid("connection resource is required"))?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or_else(|| invalid("connection parent is required"))?;
        let connection_id = resource
            .connection_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .cloned()
            .ok_or_else(|| invalid("connection id is required"))?;
        let trusted = self
            .trust
            .establish_request(context, &parent, browser::BrowserMutation::Reconnect(request))
            .await
            .map_err(|error| match error {
                ConsentTrustError::Denied => ConnectionControlError::PermissionDenied,
                ConsentTrustError::Unavailable(message) => ConnectionControlError::Unavailable(message),
            })?;
        Self::verify_trust(context, &parent, &trusted)?;
        let (connection, _) = self
            .connections
            .load_connection(&parent, &connection_id.value)
            .await
            .map_err(unavailable)?
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if connection.id.as_option() != Some(&connection_id) || connection.resource_parent.as_option() != Some(&parent)
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        if self.trust.requires_person_owner() && !browser::owned_by(connection.owner.as_option(), &context.principal) {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        match connection.lifecycle.as_known() {
            Some(
                connections_v1::ConnectionLifecycle::Active
                | connections_v1::ConnectionLifecycle::Degraded
                | connections_v1::ConnectionLifecycle::ReconnectRequired
                | connections_v1::ConnectionLifecycle::Suspended,
            ) => {}
            Some(connections_v1::ConnectionLifecycle::Revoked | connections_v1::ConnectionLifecycle::Aborted) => {
                return Err(ConnectionControlError::TerminalConnection);
            }
            _ => return Err(ConnectionControlError::ResourceNotAvailable),
        }
        let configuration = connection
            .configuration
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let configuration_digest = configuration
            .configuration_digest
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let configuration = configuration
            .configuration
            .as_option()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let release_reference = configuration
            .connector_release_ref
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let app_reference = configuration
            .provider_app_ref
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let release = self.load_release(&release_reference, true).await?;
        let definition = verified_definition(&release, &release_reference, true)?;
        let (app_reference, app) = self.load_pinned_app(&parent, &release, &app_reference).await?;
        let metadata = self
            .metadata
            .authorization_metadata(&app_reference)
            .await
            .map_err(unavailable)?;
        let environment = Self::verify_consent_app(&app, &app_reference, &release, &parent, &metadata)?;
        let authentication = configuration
            .authentication
            .as_option()
            .and_then(|authentication| authentication.method.as_ref())
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        if self.trust.requires_person_owner()
            && !matches!(
                authentication,
                connections_v1::authentication::Method::OauthAuthorizationGrant(_)
            )
        {
            return Err(ConnectionControlError::ResourceNotAvailable);
        }
        let (resource, own_grant, mcp) = match authentication {
            connections_v1::authentication::Method::OauthAuthorizationGrant(_) => (None, None, false),
            connections_v1::authentication::Method::McpOauth(mcp) => {
                (mcp.resource_uri.as_option().cloned(), None, true)
            }
            connections_v1::authentication::Method::UserExchange(exchange) => {
                if !matches!(
                    exchange.subject_source,
                    Some(connections_v1::user_exchange_grant::SubjectSource::OwnGrant(_))
                ) {
                    return Err(ConnectionControlError::UnsupportedMethod);
                }
                let own_grant = attempts_v1::OwnGrantAuthorization {
                    source_role: own_grant_role(definition)
                        .ok_or(ConnectionControlError::UnsupportedMethod)?
                        .into(),
                    actor_app_ref: exchange.actor_app_ref.clone(),
                };
                (None, Some(own_grant), false)
            }
            _ => return Err(ConnectionControlError::UnsupportedMethod),
        };
        let authority = Self::reconnect_authority(definition, &app, configuration, request)?;
        let (discovery, response_issuer_required) = Self::reconnect_discovery(definition, &app, &connection, mcp)?;
        let expected_issuer = app
            .issuer
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        let owner = connection
            .owner
            .as_option()
            .cloned()
            .ok_or(ConnectionControlError::ResourceNotAvailable)?;
        Ok(ResolvedReconnect {
            consent: ResolvedStartConnect {
                owner,
                release: release_reference,
                app: app_reference,
                authority,
                redirect_uri: attempts_v1::RedirectUri {
                    value: environment.callback_uri,
                },
                expected_issuer,
                response_issuer_required,
                discovery,
                resource,
                own_grant,
                browser: trusted.browser,
            },
            configuration_digest,
        })
    }
}
