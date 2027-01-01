//! Production browser-authorization redirect for Connector consent.
//!
//! [`ConsentService`](crate::authorization_attempts::ConsentService) commits the
//! attempt before it asks for a redirect. This module is the production
//! [`ConsentRedirect`] adapter: it re-reads the pinned ConnectorRelease and
//! ProviderApp, verifies their committed identity and standing, derives the
//! authorization endpoint from the release or the ProviderApp's recorded
//! discovery snapshot, and builds the transient authorization URL.
//!
//! The adapter never persists or logs the signed state or the redirect. It
//! returns them only in the transient
//! [`BrowserAuthorizationRedirect`](control_v1::BrowserAuthorizationRedirect)
//! reply. The state signer and the environment authorization metadata are the
//! only authorities this module cannot read from existing stores.

mod constants;
use std::collections::BTreeSet;
use std::convert::Infallible;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1 as state_v1;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1 as catalog_v1;
use trogonai_connections_proto::control::v1alpha1 as control_v1;
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1 as apps_v1;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;

use crate::admin::AdminStore;
use crate::authorization_attempts::{CallbackExchangeRoutes, ConsentRedirect};

use self::constants::{
    MAX_AUTHORIZATION_URL_LEN, MAX_DISCOVERY_METADATA_LEN, MAX_ENVIRONMENT_LEN, MAX_FIXED_PARAMETER_VALUE_LEN,
    MAX_FIXED_PARAMETERS, MAX_STATE_LEN, RESERVED_AUTHORIZATION_PARAMETERS, S256,
};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConsentRedirectError {
    #[error("authorization attempt is not available")]
    AttemptNotAvailable,
    #[error("authorization attempt is inconsistent: {0}")]
    InconsistentAttempt(&'static str),
    #[error("connector release is not available")]
    ReleaseNotAvailable,
    #[error("connector release is not usable")]
    ReleaseNotUsable,
    #[error("connector release pin does not match")]
    ReleasePinMismatch,
    #[error("provider app is not available")]
    ProviderAppNotAvailable,
    #[error("provider app is not usable")]
    ProviderAppNotUsable,
    #[error("provider app pin does not match")]
    ProviderAppPinMismatch,
    #[error("authorization endpoint is not trusted")]
    UntrustedEndpoint,
    #[error("redirect URI is not trusted")]
    UntrustedRedirect,
    #[error("OAuth profile is not supported: {0}")]
    UnsupportedProfile(&'static str),
    #[error("OAuth parameter is reserved or duplicated: {0}")]
    ParameterCollision(String),
    #[error("authorization metadata is unavailable: {0}")]
    AuthorizationMetadata(String),
    #[error("state signing failed")]
    StateSigning,
    #[error("authorization authority is unavailable: {0}")]
    Authority(String),
}

/// Read-only access to the committed release and ProviderApp authorities.
///
/// The blanket implementation uses the existing [`AdminStore`] readers, so a
/// production composition can pass the same `ConnectorRuntime` it already
/// uses for administration.
pub trait ConsentRedirectAuthority {
    type Error: std::error::Error + Send + Sync + 'static;

    fn load_release(
        &self,
        parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> impl Future<Output = Result<Option<(ConnectorRelease, u64)>, Self::Error>> + Send;

    fn load_app(
        &self,
        parent: &types::ProviderAppParent,
        app_id: &str,
    ) -> impl Future<Output = Result<Option<(ProviderApp, u64)>, Self::Error>> + Send;
}

impl<T> ConsentRedirectAuthority for T
where
    T: AdminStore + Sync,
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
}

/// Trusted per-environment authorization metadata.
///
/// `callback_uri` is the exact redirect URI registered for this environment.
/// The adapter requires the attempt's redirect URI to equal it, so a corrupted
/// or replayed attempt cannot select another callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizationMetadata {
    pub environment: String,
    pub callback_uri: String,
}

impl AuthorizationMetadata {
    /// Returns the callback host and non-default port used in signed state.
    pub fn callback_authority(&self) -> Result<String, ConsentRedirectError> {
        let callback = parse_url(&self.callback_uri, true).ok_or(ConsentRedirectError::UntrustedRedirect)?;
        if callback.scheme != "https" && !callback.is_loopback {
            return Err(ConsentRedirectError::UntrustedRedirect);
        }
        Ok(callback.authority_host())
    }
}

/// Supplies the environment's trusted authorization metadata.
pub trait AuthorizationMetadataSource {
    type Error: std::error::Error + Send + Sync + 'static;

    fn authorization_metadata(
        &self,
        app: &types::ProviderAppRef,
    ) -> impl Future<Output = Result<AuthorizationMetadata, Self::Error>> + Send;
}

/// Fixed metadata for a composition root that loads configuration at startup.
#[derive(Clone, Debug)]
pub struct StaticAuthorizationMetadata {
    metadata: AuthorizationMetadata,
}

impl StaticAuthorizationMetadata {
    pub fn new(metadata: AuthorizationMetadata) -> Self {
        Self { metadata }
    }
}

impl AuthorizationMetadataSource for StaticAuthorizationMetadata {
    type Error = Infallible;

    async fn authorization_metadata(&self, _app: &types::ProviderAppRef) -> Result<AuthorizationMetadata, Self::Error> {
        Ok(self.metadata.clone())
    }
}

/// Trusted per-environment callback metadata keyed by exact ProviderApp.
///
/// Unlike [`StaticAuthorizationMetadata`], an app without a pinned callback
/// fails closed. The composition root supplies one entry per ProviderApp it
/// serves in this environment, so a caller cannot select another app's
/// callback or a caller-provided redirect URI.
#[derive(Clone, Debug)]
pub struct PinnedAuthorizationMetadata {
    environment: String,
    callbacks: Vec<(types::ProviderAppRef, String)>,
}

impl PinnedAuthorizationMetadata {
    pub fn new(
        environment: impl Into<String>,
        callbacks: impl IntoIterator<Item = (types::ProviderAppRef, String)>,
    ) -> Result<Self, ConsentRedirectError> {
        let metadata = Self {
            environment: environment.into(),
            callbacks: callbacks.into_iter().collect(),
        };
        if metadata.environment.is_empty()
            || metadata.environment.len() > MAX_ENVIRONMENT_LEN
            || !is_printable_ascii(&metadata.environment)
        {
            return Err(ConsentRedirectError::AuthorizationMetadata(
                "environment is invalid".to_owned(),
            ));
        }
        for (index, (app, callback_uri)) in metadata.callbacks.iter().enumerate() {
            if app.provider_app_id.as_option().is_none_or(|id| id.value.is_empty())
                || !app.resource_parent.is_set()
                || metadata.callbacks[..index].iter().any(|(existing, _)| existing == app)
            {
                return Err(ConsentRedirectError::AuthorizationMetadata(
                    "provider app callback pin is invalid".to_owned(),
                ));
            }
            Environment::parse(AuthorizationMetadata {
                environment: metadata.environment.clone(),
                callback_uri: callback_uri.clone(),
            })?;
        }
        Ok(metadata)
    }

    pub fn with_callback(
        mut self,
        app: types::ProviderAppRef,
        callback_uri: impl Into<String>,
    ) -> Result<Self, ConsentRedirectError> {
        self.callbacks.push((app, callback_uri.into()));
        Self::new(self.environment, self.callbacks)
    }
}

impl AuthorizationMetadataSource for PinnedAuthorizationMetadata {
    type Error = ConsentRedirectError;

    async fn authorization_metadata(&self, app: &types::ProviderAppRef) -> Result<AuthorizationMetadata, Self::Error> {
        self.callbacks
            .iter()
            .find(|(candidate, _)| candidate == app)
            .map(|(_, callback_uri)| AuthorizationMetadata {
                environment: self.environment.clone(),
                callback_uri: callback_uri.clone(),
            })
            .ok_or_else(|| {
                ConsentRedirectError::AuthorizationMetadata(
                    "provider app has no pinned environment callback".to_owned(),
                )
            })
    }
}

/// The audience a signed state is bound to (ADR#0094 Decision 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentStateAudience {
    pub environment: String,
    pub callback_host: String,
}

/// Claims the secrets service signs into the opaque state token.
#[derive(Clone, Debug, PartialEq)]
pub struct ConsentStateClaims {
    pub attempt_id: types::AuthorizationAttemptId,
    pub nonce_id: attempts_v1::StateNonceId,
    pub audience: ConsentStateAudience,
    pub expires_at: buffa_types::google::protobuf::Timestamp,
    pub signing_key_version: attempts_v1::StateSigningKeyVersion,
}

/// Signs the single-use state token with the per-environment platform key.
pub trait ConsentStateSigner {
    type Error: std::error::Error + Send + Sync + 'static;

    fn sign_state(&self, claims: ConsentStateClaims) -> impl Future<Output = Result<String, Self::Error>> + Send;
}

/// Production [`ConsentRedirect`] backed by pinned release/app authorities.
pub struct PinnedConsentRedirect<A, M, S> {
    routes: PinnedConsentRoutes<A, M>,
    signer: S,
}

impl<A, M, S> PinnedConsentRedirect<A, M, S> {
    pub fn new(authority: A, metadata: M, signer: S) -> Self {
        Self {
            routes: PinnedConsentRoutes::new(authority, metadata),
            signer,
        }
    }
}

impl<A, M, S> ConsentRedirect for PinnedConsentRedirect<A, M, S>
where
    A: ConsentRedirectAuthority + Sync,
    M: AuthorizationMetadataSource + Sync,
    S: ConsentStateSigner + Sync,
{
    type Error = ConsentRedirectError;

    async fn redirect(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        capsule: &exchange_v1::TransactionCapsule,
    ) -> Result<control_v1::BrowserAuthorizationRedirect, Self::Error> {
        verify_capsule(attempt, capsule)?;
        let resolved = self.routes.resolve(attempt).await?;
        let state = self
            .signer
            .sign_state(resolved.state_claims.clone())
            .await
            .map_err(|_| ConsentRedirectError::StateSigning)?;
        let state = validate_signed_state(state)?;
        let authorization_url = build_authorization_url(&resolved, &state, &capsule.code_challenge)?;
        Ok(control_v1::BrowserAuthorizationRedirect {
            authorization_url,
            expires_at: attempt.expires_at.clone(),
        })
    }
}

pub(crate) struct Environment {
    pub(crate) name: String,
    pub(crate) callback_uri: String,
    pub(crate) callback_host: String,
}

impl Environment {
    pub(crate) fn parse(metadata: AuthorizationMetadata) -> Result<Self, ConsentRedirectError> {
        if metadata.environment.is_empty()
            || metadata.environment.len() > MAX_ENVIRONMENT_LEN
            || !is_printable_ascii(&metadata.environment)
        {
            return Err(ConsentRedirectError::AuthorizationMetadata(
                "environment is invalid".to_owned(),
            ));
        }
        let callback_host = metadata.callback_authority()?;
        Ok(Self {
            name: metadata.environment,
            callback_uri: metadata.callback_uri,
            callback_host,
        })
    }
}

struct ResolvedRedirect {
    endpoint: String,
    client_id: String,
    redirect_uri: String,
    scope: Option<String>,
    resource: Option<String>,
    fixed_parameters: Vec<(String, String)>,
    exchange_origin: attempts_v1::ExchangeOrigin,
    state_claims: ConsentStateClaims,
}

/// Revalidates the same release, app and environment for consent and callback.
/// A returned client ID can confirm a registration but cannot replace it.
#[derive(Clone)]
pub struct PinnedConsentRoutes<A, M> {
    authority: A,
    metadata: M,
}

impl<A, M> PinnedConsentRoutes<A, M> {
    pub fn new(authority: A, metadata: M) -> Self {
        Self { authority, metadata }
    }
}

impl<A, M> CallbackExchangeRoutes for PinnedConsentRoutes<A, M>
where
    A: ConsentRedirectAuthority + Sync,
    M: AuthorizationMetadataSource + Sync,
{
    type Error = ConsentRedirectError;

    async fn exchange_origin(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
        response_client_id: Option<&str>,
    ) -> Result<Option<attempts_v1::ExchangeOrigin>, Self::Error> {
        let resolved = match self.resolve(attempt).await {
            Ok(resolved) => resolved,
            Err(error @ (ConsentRedirectError::Authority(_) | ConsentRedirectError::AuthorizationMetadata(_))) => {
                return Err(error);
            }
            Err(_) => return Ok(None),
        };
        if response_client_id.is_some_and(|id| id != resolved.client_id) {
            return Ok(None);
        }
        Ok(Some(resolved.exchange_origin))
    }
}

impl<A, M> PinnedConsentRoutes<A, M>
where
    A: ConsentRedirectAuthority + Sync,
    M: AuthorizationMetadataSource + Sync,
{
    async fn resolve(
        &self,
        attempt: &state_v1::AuthorizationAttempt,
    ) -> Result<ResolvedRedirect, ConsentRedirectError> {
        let app_ref = attempt
            .target
            .as_option()
            .and_then(|target| target.provider_app.as_option())
            .ok_or(ConsentRedirectError::InconsistentAttempt("app ref"))?;
        let metadata = self
            .metadata
            .authorization_metadata(app_ref)
            .await
            .map_err(|error| ConsentRedirectError::AuthorizationMetadata(error.to_string()))?;
        let environment = Environment::parse(metadata)?;
        if attempt.phase.as_known() != Some(attempts_v1::AuthorizationAttemptPhase::AwaitingConsent) {
            return Err(ConsentRedirectError::AttemptNotAvailable);
        }
        let attempt_id = attempt
            .attempt_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConsentRedirectError::InconsistentAttempt("attempt id"))?;
        let parent = attempt
            .resource_parent
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("resource parent"))?;
        let target = attempt
            .target
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("target"))?;
        if target.resource_parent.as_option() != Some(parent) {
            return Err(ConsentRedirectError::InconsistentAttempt("target parent"));
        }
        let request = attempt
            .request
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("request"))?;
        if request
            .expected_issuer
            .as_option()
            .is_none_or(|issuer| issuer.value.is_empty())
        {
            return Err(ConsentRedirectError::InconsistentAttempt("issuer"));
        }
        let callback = attempt
            .callback
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("callback"))?;
        let expires_at = attempt
            .expires_at
            .as_option()
            .filter(|expiry| expiry.seconds > 0 && (0..1_000_000_000).contains(&expiry.nanos))
            .cloned()
            .ok_or(ConsentRedirectError::InconsistentAttempt("expiry"))?;

        let release_ref = target
            .connector_release
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("release ref"))?;
        let release = self.load_release(release_ref).await?;
        let definition = verified_definition(&release, release_ref, target)?;
        let oauth = definition
            .oauth
            .as_option()
            .ok_or(ConsentRedirectError::UnsupportedProfile("oauth profile"))?;
        if !definition.authentication_methods.iter().any(|method| {
            matches!(
                method.as_known(),
                Some(
                    catalog_v1::AuthenticationMethod::OauthAuthorizationCode
                        | catalog_v1::AuthenticationMethod::McpOauth
                )
            )
        }) {
            return Err(ConsentRedirectError::UnsupportedProfile("authentication method"));
        }
        if oauth.pkce.as_known() != Some(catalog_v1::PkceRequirement::S256) {
            return Err(ConsentRedirectError::UnsupportedProfile("pkce"));
        }

        let app_ref = target
            .provider_app
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("app ref"))?;
        let app = self.load_app(app_ref).await?;
        verify_app(&app, app_ref, &release, parent, request)?;
        let client = resolve_client(&app, oauth, &environment)?;
        verify_client_discovery(&app, &client, request, oauth)?;

        let redirect_uri = request
            .redirect_uri
            .as_option()
            .map(|uri| uri.value.as_str())
            .filter(|uri| !uri.is_empty())
            .ok_or(ConsentRedirectError::InconsistentAttempt("redirect uri"))?;
        if redirect_uri != environment.callback_uri {
            return Err(ConsentRedirectError::UntrustedRedirect);
        }
        if !client.redirect_uris.is_empty() && !client.redirect_uris.iter().any(|registered| registered == redirect_uri)
        {
            return Err(ConsentRedirectError::UntrustedRedirect);
        }

        let (endpoint, exchange_origin) = resolve_endpoints(definition, oauth, request, &app)?;
        let scope = resolve_scope(request, oauth, &client)?;
        let resource = resolve_resource(request, definition)?;
        let fixed_parameters = resolve_fixed_parameters(oauth)?;
        let nonce = callback
            .state_nonce_id
            .as_option()
            .filter(|nonce| !nonce.value.is_empty())
            .cloned()
            .ok_or(ConsentRedirectError::InconsistentAttempt("state nonce"))?;
        let signing_key_version = callback
            .state_signing_version
            .as_option()
            .filter(|version| version.value > 0)
            .cloned()
            .ok_or(ConsentRedirectError::InconsistentAttempt("state signing version"))?;
        let state_claims = ConsentStateClaims {
            attempt_id: attempt_id.clone(),
            nonce_id: nonce,
            audience: ConsentStateAudience {
                environment: environment.name.clone(),
                callback_host: environment.callback_host.clone(),
            },
            expires_at,
            signing_key_version,
        };
        Ok(ResolvedRedirect {
            endpoint,
            client_id: client.client_id,
            redirect_uri: redirect_uri.to_owned(),
            scope,
            resource,
            fixed_parameters,
            exchange_origin,
            state_claims,
        })
    }

    async fn load_release(
        &self,
        reference: &types::ConnectorReleaseRef,
    ) -> Result<ConnectorRelease, ConsentRedirectError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("release parent"))?;
        let release_id = reference
            .release_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConsentRedirectError::InconsistentAttempt("release id"))?;
        let (release, _) = self
            .authority
            .load_release(parent, &release_id.value)
            .await
            .map_err(|error| ConsentRedirectError::Authority(error.to_string()))?
            .ok_or(ConsentRedirectError::ReleaseNotAvailable)?;
        verify_release(&release, reference, parent)?;
        Ok(release)
    }

    async fn load_app(&self, reference: &types::ProviderAppRef) -> Result<ProviderApp, ConsentRedirectError> {
        let parent = reference
            .resource_parent
            .as_option()
            .ok_or(ConsentRedirectError::InconsistentAttempt("app parent"))?;
        let app_id = reference
            .provider_app_id
            .as_option()
            .filter(|id| !id.value.is_empty())
            .ok_or(ConsentRedirectError::InconsistentAttempt("app id"))?;
        let (app, _) = self
            .authority
            .load_app(parent, &app_id.value)
            .await
            .map_err(|error| ConsentRedirectError::Authority(error.to_string()))?
            .ok_or(ConsentRedirectError::ProviderAppNotAvailable)?;
        Ok(app)
    }
}

fn verify_capsule(
    attempt: &state_v1::AuthorizationAttempt,
    capsule: &exchange_v1::TransactionCapsule,
) -> Result<(), ConsentRedirectError> {
    if capsule.capsule_ref.as_option() != attempt.capsule_ref.as_option()
        || capsule
            .capsule_ref
            .as_option()
            .is_none_or(|reference| reference.id.is_empty())
    {
        return Err(ConsentRedirectError::InconsistentAttempt("capsule"));
    }
    if capsule.code_challenge_method != S256
        || capsule.code_challenge.len() != 43
        || !capsule
            .code_challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(ConsentRedirectError::InconsistentAttempt("pkce challenge"));
    }
    Ok(())
}

fn verify_release(
    release: &ConnectorRelease,
    reference: &types::ConnectorReleaseRef,
    parent: &types::ConnectorReleaseParent,
) -> Result<(), ConsentRedirectError> {
    if release.release_id.as_option() != reference.release_id.as_option()
        || release.resource_parent.as_option() != Some(parent)
        || release.definition_digest.as_option() != reference.definition_digest.as_option()
    {
        return Err(ConsentRedirectError::ReleasePinMismatch);
    }
    Ok(())
}

fn verified_definition<'a>(
    release: &'a ConnectorRelease,
    reference: &types::ConnectorReleaseRef,
    target: &attempts_v1::AuthorizationTarget,
) -> Result<&'a catalog_v1::ConnectorDefinition, ConsentRedirectError> {
    match release.standing.as_known() {
        Some(catalog_v1::ConnectorReleaseStanding::Published) => {}
        Some(catalog_v1::ConnectorReleaseStanding::Deprecated) if target.reconnect.is_set() => {}
        _ => return Err(ConsentRedirectError::ReleaseNotUsable),
    }
    let digest = reference
        .definition_digest
        .as_option()
        .ok_or(ConsentRedirectError::ReleasePinMismatch)?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || release.definition_bytes.is_empty()
        || Sha256::digest(&release.definition_bytes).as_slice() != digest.value.as_slice()
    {
        return Err(ConsentRedirectError::ReleasePinMismatch);
    }
    let definition = release
        .definition
        .as_option()
        .ok_or(ConsentRedirectError::ReleasePinMismatch)?;
    let decoded = catalog_v1::ConnectorDefinition::decode_from_slice(&release.definition_bytes)
        .map_err(|_| ConsentRedirectError::ReleasePinMismatch)?;
    if &decoded != definition {
        return Err(ConsentRedirectError::ReleasePinMismatch);
    }
    Ok(definition)
}

fn verify_app(
    app: &ProviderApp,
    reference: &types::ProviderAppRef,
    release: &ConnectorRelease,
    parent: &types::ProjectResourceParent,
    request: &attempts_v1::AuthorizationRequest,
) -> Result<(), ConsentRedirectError> {
    let app_parent = reference
        .resource_parent
        .as_option()
        .ok_or(ConsentRedirectError::ProviderAppPinMismatch)?;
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
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    if app.lifecycle.as_known() != Some(apps_v1::ProviderAppLifecycle::Active) {
        return Err(ConsentRedirectError::ProviderAppNotUsable);
    }
    match app_parent.scope.as_ref() {
        Some(types::provider_app_parent::Scope::Project(project)) if project.as_ref() == parent => {}
        Some(types::provider_app_parent::Scope::Platform(_)) => {}
        _ => return Err(ConsentRedirectError::ProviderAppPinMismatch),
    }
    let origin = app
        .origin
        .as_known()
        .ok_or(ConsentRedirectError::ProviderAppPinMismatch)?;
    let platform_managed = origin == apps_v1::ProviderAppOrigin::PlatformManaged;
    if platform_managed != matches!(app_parent.scope, Some(types::provider_app_parent::Scope::Platform(_))) {
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    Ok(())
}

struct ClientBinding {
    client_id: String,
    redirect_uris: Vec<String>,
    scope_ceiling: Vec<types::ProviderScope>,
    client_authentication_method: types::ClientAuthenticationMethod,
    discovery_snapshot_digest: Option<types::Digest>,
}

fn resolve_client(
    app: &ProviderApp,
    oauth: &catalog_v1::OAuthProfile,
    environment: &Environment,
) -> Result<ClientBinding, ConsentRedirectError> {
    let kind = app
        .kind
        .as_option()
        .and_then(|kind| kind.kind.as_ref())
        .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
    let binding = match kind {
        apps_v1::provider_app_kind::Kind::OauthClient(client) => {
            if client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
                || client.redirect_uris.is_empty()
            {
                return Err(ConsentRedirectError::ProviderAppNotUsable);
            }
            ClientBinding {
                client_id: client.client_id.clone(),
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: client.scope_ceiling.clone(),
                client_authentication_method: client
                    .client_authentication_method
                    .as_known()
                    .ok_or(ConsentRedirectError::ProviderAppNotUsable)?,
                discovery_snapshot_digest: client.discovery_snapshot_digest.as_option().cloned(),
            }
            .validate_material(client.client_secret.is_set(), client.signing_key.is_set())?
        }
        apps_v1::provider_app_kind::Kind::ClientIdMetadataDocument(client) => {
            let document = parse_url(&client.document_url, false)
                .filter(|url| url.scheme == "https" && url.path.len() > 1)
                .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
            if app.origin.as_known() != Some(apps_v1::ProviderAppOrigin::PlatformManaged)
                || client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
                || document.authority_host() != environment.callback_host
            {
                return Err(ConsentRedirectError::ProviderAppNotUsable);
            }
            let binding = ClientBinding {
                client_id: client.document_url.clone(),
                redirect_uris: Vec::new(),
                scope_ceiling: Vec::new(),
                client_authentication_method: client
                    .client_authentication_method
                    .as_known()
                    .ok_or(ConsentRedirectError::ProviderAppNotUsable)?,
                discovery_snapshot_digest: Some(
                    client
                        .discovery_snapshot_digest
                        .as_option()
                        .cloned()
                        .ok_or(ConsentRedirectError::ProviderAppNotUsable)?,
                ),
            };
            if binding.client_authentication_method != types::ClientAuthenticationMethod::None
                && binding.client_authentication_method != types::ClientAuthenticationMethod::PrivateKeyJwt
            {
                return Err(ConsentRedirectError::ProviderAppNotUsable);
            }
            binding.validate_material(false, client.signing_key.is_set())?
        }
        apps_v1::provider_app_kind::Kind::DynamicClient(client) => {
            if client.issuer.as_option() != app.issuer.as_option()
                || client.issuer.as_option().is_none_or(|issuer| issuer.value.is_empty())
                || client.redirect_uris.is_empty()
            {
                return Err(ConsentRedirectError::ProviderAppNotUsable);
            }
            let binding = ClientBinding {
                client_id: client.client_id.clone(),
                redirect_uris: client.redirect_uris.clone(),
                scope_ceiling: Vec::new(),
                client_authentication_method: client
                    .client_authentication_method
                    .as_known()
                    .ok_or(ConsentRedirectError::ProviderAppNotUsable)?,
                discovery_snapshot_digest: Some(
                    client
                        .discovery_snapshot_digest
                        .as_option()
                        .cloned()
                        .ok_or(ConsentRedirectError::ProviderAppNotUsable)?,
                ),
            };
            binding.validate_material(client.client_secret.is_set(), client.signing_key.is_set())?
        }
        apps_v1::provider_app_kind::Kind::GrantClient(_) | apps_v1::provider_app_kind::Kind::InstallationApp(_) => {
            return Err(ConsentRedirectError::UnsupportedProfile("app kind"));
        }
    };
    if binding.client_id.is_empty()
        || !is_printable_ascii(&binding.client_id)
        || !oauth
            .client_authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(binding.client_authentication_method))
    {
        return Err(ConsentRedirectError::ProviderAppNotUsable);
    }
    Ok(binding)
}

impl ClientBinding {
    fn validate_material(self, client_secret: bool, signing_key: bool) -> Result<Self, ConsentRedirectError> {
        let valid = match self.client_authentication_method {
            types::ClientAuthenticationMethod::None => !client_secret && !signing_key,
            types::ClientAuthenticationMethod::ClientSecretBasic
            | types::ClientAuthenticationMethod::ClientSecretPost => client_secret && !signing_key,
            types::ClientAuthenticationMethod::PrivateKeyJwt => !client_secret && signing_key,
            _ => false,
        };
        if !valid {
            return Err(ConsentRedirectError::ProviderAppNotUsable);
        }
        Ok(self)
    }
}

fn verify_client_discovery(
    app: &ProviderApp,
    client: &ClientBinding,
    request: &attempts_v1::AuthorizationRequest,
    oauth: &catalog_v1::OAuthProfile,
) -> Result<(), ConsentRedirectError> {
    let discovered = matches!(
        oauth.endpoints,
        Some(catalog_v1::o_auth_profile::Endpoints::Discovered(_))
    );
    let pin = request
        .discovery
        .as_option()
        .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option());
    match (&client.discovery_snapshot_digest, pin) {
        (Some(client_digest), Some(pin)) => {
            if client_digest != pin {
                return Err(ConsentRedirectError::ProviderAppPinMismatch);
            }
            verify_app_discovery(app, client_digest, request)?;
        }
        (Some(client_digest), None) => verify_app_discovery(app, client_digest, request)?,
        (None, Some(_)) => return Err(ConsentRedirectError::ProviderAppPinMismatch),
        (None, None) => {
            if discovered || app.discovery.is_set() {
                return Err(ConsentRedirectError::ProviderAppPinMismatch);
            }
        }
    }
    Ok(())
}

fn verify_app_discovery(
    app: &ProviderApp,
    client_digest: &types::Digest,
    request: &attempts_v1::AuthorizationRequest,
) -> Result<(), ConsentRedirectError> {
    let discovery = app
        .discovery
        .as_option()
        .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
    let snapshot = discovery
        .snapshot
        .as_option()
        .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
    if snapshot.digest.as_option() != Some(client_digest)
        || snapshot.issuer.as_option() != request.expected_issuer.as_option()
    {
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    verify_metadata_digest(snapshot)
}

fn resolve_endpoints(
    definition: &catalog_v1::ConnectorDefinition,
    oauth: &catalog_v1::OAuthProfile,
    request: &attempts_v1::AuthorizationRequest,
    app: &ProviderApp,
) -> Result<(String, attempts_v1::ExchangeOrigin), ConsentRedirectError> {
    match oauth.endpoints.as_ref() {
        Some(catalog_v1::o_auth_profile::Endpoints::Declared(endpoints)) => {
            if request.discovery.is_set() {
                return Err(ConsentRedirectError::InconsistentAttempt("discovery pin"));
            }
            if endpoints.issuer.as_option() != request.expected_issuer.as_option() {
                return Err(ConsentRedirectError::InconsistentAttempt("issuer"));
            }
            let endpoint = endpoints
                .authorization_url
                .as_deref()
                .filter(|endpoint| !endpoint.is_empty())
                .ok_or(ConsentRedirectError::UnsupportedProfile("authorization endpoint"))?;
            validate_endpoint(endpoint, &definition.egress_hosts)?;
            if endpoints.exchange_url.is_empty() {
                return Err(ConsentRedirectError::UnsupportedProfile("exchange endpoint"));
            }
            let origin = validate_endpoint(&endpoints.exchange_url, &definition.egress_hosts)?;
            if let Some(revocation) = endpoints.revocation_url.as_deref().filter(|url| !url.is_empty()) {
                validate_endpoint(revocation, &definition.egress_hosts)?;
            }
            Ok((endpoint.to_owned(), origin))
        }
        Some(catalog_v1::o_auth_profile::Endpoints::Discovered(_)) => {
            let pin = request
                .discovery
                .as_option()
                .and_then(|discovery| discovery.authorization_server_metadata_digest.as_option())
                .ok_or(ConsentRedirectError::InconsistentAttempt("discovery pin"))?;
            let discovery = app
                .discovery
                .as_option()
                .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
            let snapshot = discovery
                .snapshot
                .as_option()
                .ok_or(ConsentRedirectError::ProviderAppNotUsable)?;
            if snapshot.digest.as_option() != Some(pin)
                || snapshot.issuer.as_option() != request.expected_issuer.as_option()
                || snapshot
                    .specification_revision
                    .as_option()
                    .is_none_or(|revision| revision.value.is_empty())
            {
                return Err(ConsentRedirectError::ProviderAppPinMismatch);
            }
            verify_metadata_digest(snapshot)?;
            let metadata = parse_authorization_metadata(&snapshot.metadata, request)?;
            validate_endpoint(&metadata.authorization_endpoint, &discovery.endpoint_origins)?;
            let origin = validate_endpoint(&metadata.token_endpoint, &discovery.endpoint_origins)?;
            Ok((metadata.authorization_endpoint, origin))
        }
        None => Err(ConsentRedirectError::UnsupportedProfile("endpoints")),
    }
}

fn verify_metadata_digest(snapshot: &types::DiscoverySnapshot) -> Result<(), ConsentRedirectError> {
    let digest = snapshot
        .digest
        .as_option()
        .ok_or(ConsentRedirectError::ProviderAppPinMismatch)?;
    if digest.algorithm != "sha256"
        || digest.value.len() != 32
        || snapshot.metadata.is_empty()
        || snapshot.metadata.len() > MAX_DISCOVERY_METADATA_LEN
        || Sha256::digest(&snapshot.metadata).as_slice() != digest.value.as_slice()
    {
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    Ok(())
}

struct AuthorizationServerMetadata {
    authorization_endpoint: String,
    token_endpoint: String,
}

#[derive(serde::Deserialize)]
struct AuthorizationServerMetadataDocument {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

fn parse_authorization_metadata(
    bytes: &[u8],
    request: &attempts_v1::AuthorizationRequest,
) -> Result<AuthorizationServerMetadata, ConsentRedirectError> {
    if bytes.is_empty() || bytes.len() > MAX_DISCOVERY_METADATA_LEN {
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    let document: AuthorizationServerMetadataDocument =
        serde_json::from_slice(bytes).map_err(|_| ConsentRedirectError::ProviderAppPinMismatch)?;
    if document.issuer
        != request
            .expected_issuer
            .as_option()
            .map(|issuer| issuer.value.as_str())
            .unwrap_or_default()
        || !document
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == S256)
        || document.authorization_response_iss_parameter_supported != request.response_issuer_required
    {
        return Err(ConsentRedirectError::ProviderAppPinMismatch);
    }
    Ok(AuthorizationServerMetadata {
        authorization_endpoint: document.authorization_endpoint,
        token_endpoint: document.token_endpoint,
    })
}

fn resolve_scope(
    request: &attempts_v1::AuthorizationRequest,
    oauth: &catalog_v1::OAuthProfile,
    client: &ClientBinding,
) -> Result<Option<String>, ConsentRedirectError> {
    let normalization = oauth
        .scope_normalization
        .as_known()
        .ok_or(ConsentRedirectError::UnsupportedProfile("scope normalization"))?;
    let separator = match oauth.scope_separator.as_known() {
        Some(catalog_v1::ScopeSeparator::Space) => " ",
        Some(catalog_v1::ScopeSeparator::Comma) => ",",
        _ => return Err(ConsentRedirectError::UnsupportedProfile("scope separator")),
    };
    let authority = request
        .authority
        .as_option()
        .ok_or(ConsentRedirectError::InconsistentAttempt("authority"))?;
    let release_required = scope_set(&oauth.required_scopes, normalization)?;
    let release_optional = scope_set(&oauth.optional_scopes, normalization)?;
    if !release_required.is_disjoint(&release_optional) {
        return Err(ConsentRedirectError::UnsupportedProfile("scope sets"));
    }
    let required = scope_set(&authority.required_scopes, normalization)?;
    let optional = scope_set(&authority.optional_scopes, normalization)?;
    if required != release_required || !optional.is_subset(&release_optional) || !required.is_disjoint(&optional) {
        return Err(ConsentRedirectError::UnsupportedProfile("requested scopes"));
    }
    if !client.scope_ceiling.is_empty() {
        let ceiling = scope_set(&client.scope_ceiling, normalization)?;
        if !required.union(&optional).all(|scope| ceiling.contains(scope)) {
            return Err(ConsentRedirectError::UnsupportedProfile("scope ceiling"));
        }
    }
    let values = authority
        .required_scopes
        .iter()
        .chain(&authority.optional_scopes)
        .map(|scope| scope.value.as_str())
        .collect::<Vec<_>>();
    Ok((!values.is_empty()).then(|| values.join(separator)))
}

fn scope_set(
    scopes: &[types::ProviderScope],
    normalization: catalog_v1::ScopeNormalization,
) -> Result<BTreeSet<String>, ConsentRedirectError> {
    let mut values = BTreeSet::new();
    for scope in scopes {
        if !is_scope_token(&scope.value) {
            return Err(ConsentRedirectError::UnsupportedProfile("scope value"));
        }
        let normalized = match normalization {
            catalog_v1::ScopeNormalization::Exact => scope.value.clone(),
            catalog_v1::ScopeNormalization::AsciiCaseInsensitive => scope.value.to_ascii_lowercase(),
            _ => return Err(ConsentRedirectError::UnsupportedProfile("scope normalization")),
        };
        if !values.insert(normalized) {
            return Err(ConsentRedirectError::UnsupportedProfile("scope value"));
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

fn resolve_resource(
    request: &attempts_v1::AuthorizationRequest,
    definition: &catalog_v1::ConnectorDefinition,
) -> Result<Option<String>, ConsentRedirectError> {
    let Some(resource) = request.resource.as_option() else {
        let supports_oauth = definition
            .authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(catalog_v1::AuthenticationMethod::OauthAuthorizationCode));
        let supports_mcp = definition
            .authentication_methods
            .iter()
            .any(|method| method.as_known() == Some(catalog_v1::AuthenticationMethod::McpOauth));
        if supports_mcp && !supports_oauth {
            return Err(ConsentRedirectError::InconsistentAttempt("resource"));
        }
        return Ok(None);
    };
    if definition.mcp.as_option().is_none()
        || request
            .discovery
            .as_option()
            .and_then(|discovery| discovery.protected_resource_metadata_digest.as_option())
            .is_none()
    {
        return Err(ConsentRedirectError::InconsistentAttempt("resource"));
    }
    let parsed = parse_url(&resource.value, false)
        .filter(|url| url.scheme == "https" && url.host == url.host.to_ascii_lowercase())
        .ok_or(ConsentRedirectError::InconsistentAttempt("resource"))?;
    if parsed.path.contains('?') || parsed.path.contains('#') {
        return Err(ConsentRedirectError::InconsistentAttempt("resource"));
    }
    Ok(Some(resource.value.clone()))
}

fn resolve_fixed_parameters(oauth: &catalog_v1::OAuthProfile) -> Result<Vec<(String, String)>, ConsentRedirectError> {
    let Some(parameters) = oauth.request_parameters.as_option() else {
        return Ok(Vec::new());
    };
    validate_fixed_parameter_stage(&parameters.code_exchange)?;
    validate_fixed_parameter_stage(&parameters.refresh)?;
    validate_fixed_parameter_stage(&parameters.authorization)?;
    let mut resolved = Vec::with_capacity(parameters.authorization.len());
    for parameter in &parameters.authorization {
        resolved.push((parameter.key.clone(), parameter.value.clone()));
    }
    Ok(resolved)
}

fn validate_fixed_parameter_stage(parameters: &[catalog_v1::OAuthFixedParameter]) -> Result<(), ConsentRedirectError> {
    if parameters.len() > MAX_FIXED_PARAMETERS {
        return Err(ConsentRedirectError::ParameterCollision(
            "too many authorization parameters".to_owned(),
        ));
    }
    let mut keys = BTreeSet::new();
    for parameter in parameters {
        if !is_fixed_parameter_key(&parameter.key)
            || RESERVED_AUTHORIZATION_PARAMETERS.contains(&parameter.key.as_str())
            || !keys.insert(parameter.key.clone())
        {
            return Err(ConsentRedirectError::ParameterCollision(parameter.key.clone()));
        }
        if parameter.value.len() > MAX_FIXED_PARAMETER_VALUE_LEN
            || parameter.value.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        {
            return Err(ConsentRedirectError::ParameterCollision(parameter.key.clone()));
        }
    }
    Ok(())
}

fn is_fixed_parameter_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && key.len() <= 64
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

fn validate_signed_state(state: String) -> Result<String, ConsentRedirectError> {
    if state.is_empty() || state.len() > MAX_STATE_LEN || !is_visible_ascii(&state) {
        return Err(ConsentRedirectError::StateSigning);
    }
    Ok(state)
}

fn build_authorization_url(
    resolved: &ResolvedRedirect,
    state: &str,
    code_challenge: &str,
) -> Result<String, ConsentRedirectError> {
    let mut url = String::with_capacity(resolved.endpoint.len() + 256);
    url.push_str(&resolved.endpoint);
    url.push('?');
    let mut first = true;
    push_parameter(&mut url, &mut first, "response_type", "code");
    push_parameter(&mut url, &mut first, "client_id", &resolved.client_id);
    push_parameter(&mut url, &mut first, "redirect_uri", &resolved.redirect_uri);
    if let Some(scope) = &resolved.scope {
        push_parameter(&mut url, &mut first, "scope", scope);
    }
    if let Some(resource) = &resolved.resource {
        push_parameter(&mut url, &mut first, "resource", resource);
    }
    push_parameter(&mut url, &mut first, "state", state);
    push_parameter(&mut url, &mut first, "code_challenge", code_challenge);
    push_parameter(&mut url, &mut first, "code_challenge_method", S256);
    for (key, value) in &resolved.fixed_parameters {
        push_parameter(&mut url, &mut first, key, value);
    }
    if url.len() > MAX_AUTHORIZATION_URL_LEN
        || !url.starts_with("https://")
        || url.contains('#')
        || !is_printable_ascii(&url)
    {
        return Err(ConsentRedirectError::UntrustedEndpoint);
    }
    Ok(url)
}

fn push_parameter(url: &mut String, first: &mut bool, key: &str, value: &str) {
    if !*first {
        url.push('&');
    }
    *first = false;
    url.push_str(&percent_encode(key));
    url.push('=');
    url.push_str(&percent_encode(value));
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
            }
        }
    }
    encoded
}

fn is_visible_ascii(value: &str) -> bool {
    value.bytes().all(|byte| (0x21..0x7f).contains(&byte))
}

fn is_printable_ascii(value: &str) -> bool {
    value.bytes().all(|byte| (0x20..0x7f).contains(&byte))
}

pub(crate) struct ParsedUrl<'a> {
    pub(crate) scheme: &'a str,
    pub(crate) host: &'a str,
    pub(crate) port: u16,
    pub(crate) path: &'a str,
    pub(crate) is_loopback: bool,
}

impl ParsedUrl<'_> {
    pub(crate) fn authority_host(&self) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.to_owned()
        };
        if self.port == default_port {
            host
        } else {
            format!("{host}:{}", self.port)
        }
    }
}

pub(crate) fn parse_url(value: &str, allow_http_loopback: bool) -> Option<ParsedUrl<'_>> {
    if value.is_empty() || !is_printable_ascii(value) || value.bytes().any(|byte| byte == b' ' || byte == b'@') {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    if scheme != "https" && !(allow_http_loopback && scheme == "http") {
        return None;
    }
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path = &rest[authority_end..];
    if authority.is_empty() || path.contains('?') || path.contains('#') {
        return None;
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = parse_authority(authority, default_port)?;
    let is_loopback = host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost");
    if scheme == "http" && !is_loopback {
        return None;
    }
    Some(ParsedUrl {
        scheme,
        host,
        port,
        path,
        is_loopback,
    })
}

fn parse_authority(authority: &str, default_port: u16) -> Option<(&str, u16)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = match tail {
            "" => default_port,
            _ => tail.strip_prefix(':')?.parse::<u16>().ok().filter(|port| *port > 0)?,
        };
        return Some((host, port));
    }
    let mut parts = authority.split(':');
    let host = parts.next()?;
    let port = match (parts.next(), parts.next()) {
        (None, None) => default_port,
        (Some(port), None) => port.parse::<u16>().ok().filter(|port| *port > 0)?,
        _ => return None,
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return None;
    }
    Some((host, port))
}

fn validate_endpoint(
    endpoint: &str,
    allowed_hosts: &[EgressHost],
) -> Result<attempts_v1::ExchangeOrigin, ConsentRedirectError> {
    let parsed = parse_url(endpoint, false)
        .filter(|url| url.scheme == "https")
        .ok_or(ConsentRedirectError::UntrustedEndpoint)?;
    if !allowed_hosts.iter().any(|allowed| {
        allowed.port > 0
            && allowed.port <= u32::from(u16::MAX)
            && parsed.port == allowed.port as u16
            && parsed.host.eq_ignore_ascii_case(&allowed.host)
    }) {
        return Err(ConsentRedirectError::UntrustedEndpoint);
    }
    Ok(attempts_v1::ExchangeOrigin {
        host: parsed.host.to_ascii_lowercase(),
        port: u32::from(parsed.port),
    })
}
