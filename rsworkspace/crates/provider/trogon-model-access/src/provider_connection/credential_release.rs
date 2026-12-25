//! Releases a stored API key for a trusted native model invocation.

use std::collections::HashMap;
use std::num::NonZeroU16;

use std::time::SystemTime;

use axum::http::header::{AUTHORIZATION, HOST, HeaderName, PROXY_AUTHORIZATION};
use axum::http::{HeaderValue, Request, Uri};
use trogon_credential_domain::{AuditCorrelationId, CredentialKey, CredentialVersion, InjectionLocation, ReleaseHost};
use trogon_nats::RequestClient;
use trogon_secrets_client::{
    ReleaseClient, ReleaseDestination, ReleaseError, ReleaseRequest, ReleasedValue, RuntimeService, TenantAccount,
};
use trogon_std::time::EpochClock;
use trogonai_proto::agents::agents::v1alpha1::Digest;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::commands::domain::{CredentialBindingId, ProviderConnectionId, Sha256Digest};
use super::commands::{ProviderConnectionState, ProviderConnectionValidationError, validate_state};
use super::managed_route::configuration_supports_scheme;

/// Tenant and exact Provider Connection binding selected by trusted route admission.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelCredentialBinding {
    tenant: TenantAccount,
    connection_id: ProviderConnectionId,
    binding_id: CredentialBindingId,
}

impl ModelCredentialBinding {
    pub fn new(tenant: TenantAccount, connection_id: ProviderConnectionId, binding_id: CredentialBindingId) -> Self {
        Self {
            tenant,
            connection_id,
            binding_id,
        }
    }
    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn connection_id(&self) -> &ProviderConnectionId {
        &self.connection_id
    }

    pub fn binding_id(&self) -> &CredentialBindingId {
        &self.binding_id
    }
}

/// Custody-provisioned association to a credential that already exists at the release service.
///
/// The address is supplied by the custodian. Neither the reference nor the
/// connection's hierarchy node can be used to derive its custody owner.
pub struct ModelCredentialMapping {
    binding: ModelCredentialBinding,
    configuration_digest: Sha256Digest,
    binding_digest: Sha256Digest,
    secret_ref: SecretRef,
    credential: CredentialKey,
}

impl ModelCredentialMapping {
    pub fn new(
        binding: ModelCredentialBinding,
        configuration_digest: Sha256Digest,
        binding_digest: Sha256Digest,
        secret_ref: SecretRef,
        credential: CredentialKey,
    ) -> Result<Self, ModelCredentialMappingError> {
        if secret_ref.id.len() != 43
            || !secret_ref
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(ModelCredentialMappingError::InvalidSecretReference);
        }
        Ok(Self {
            binding,
            configuration_digest,
            binding_digest,
            secret_ref,
            credential,
        })
    }
}

/// Immutable pilot inventory of custody-approved stored API key associations.
pub struct ModelCredentialMappings(HashMap<ModelCredentialBinding, ModelCredentialMapping>);

impl ModelCredentialMappings {
    pub fn new(
        mappings: impl IntoIterator<Item = ModelCredentialMapping>,
    ) -> Result<Self, ModelCredentialMappingError> {
        let mut by_binding = HashMap::new();
        let mut by_reference = HashMap::new();
        for mapping in mappings {
            let reference = (mapping.binding.tenant.clone(), mapping.secret_ref.id.clone());
            if by_binding.contains_key(&mapping.binding) {
                return Err(ModelCredentialMappingError::DuplicateBinding);
            }
            let credential = by_reference
                .entry(reference)
                .or_insert_with(|| mapping.credential.clone());
            if credential != &mapping.credential {
                return Err(ModelCredentialMappingError::ConflictingReference);
            }
            by_binding.insert(mapping.binding.clone(), mapping);
        }
        Ok(Self(by_binding))
    }

    /// Checks that a pending registration matches the custodian-provisioned inventory.
    /// The caller supplies the approved URI and the tenant from its authenticated context.
    pub fn verify_pending_binding(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
    ) -> Result<(), ModelCredentialReleaseError> {
        let destination = request_destination(approved_uri).ok_or(ModelCredentialReleaseError::DestinationMismatch)?;
        self.authorized_mapping(pinned_binding, state, &destination, CredentialUse::Validation)?;
        Ok(())
    }

    pub fn matches_credential(&self, binding: &ModelCredentialBinding, expected: &Sha256Digest) -> bool {
        self.credential_digest(binding).as_ref() == Some(expected)
    }

    pub fn credential_digest(&self, binding: &ModelCredentialBinding) -> Option<Sha256Digest> {
        self.0
            .get(binding)
            .map(|mapping| credential_digest(&mapping.credential))
    }

    fn authorized_mapping(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_destination: &ReleaseDestination,
        purpose: CredentialUse<'_>,
    ) -> Result<AuthorizedCredential<'_>, ModelCredentialReleaseError> {
        validate_state(state.as_ref())?;
        let Some(state_v1::state::State::Present(connection)) = state.state.as_ref() else {
            return Err(ModelCredentialReleaseError::IneligibleBinding);
        };
        let (connection_lifecycle, binding_lifecycle) = purpose.lifecycles();
        if connection.lifecycle.as_known() != Some(connection_lifecycle)
            || !connection
                .id
                .as_option()
                .is_some_and(|id| id.value == pinned_binding.connection_id.as_str())
        {
            return Err(ModelCredentialReleaseError::IneligibleBinding);
        }
        let binding = connection
            .bindings
            .iter()
            .filter(|state| state.lifecycle.as_known() == Some(binding_lifecycle))
            .filter_map(|state| state.binding.as_option())
            .find(|binding| {
                binding
                    .id
                    .as_option()
                    .is_some_and(|id| id.value == pinned_binding.binding_id.as_str())
            })
            .ok_or(ModelCredentialReleaseError::IneligibleBinding)?;
        let configuration = connection
            .configuration
            .as_option()
            .ok_or(ModelCredentialReleaseError::IneligibleBinding)?;
        let (secret_ref, presentation) = stored_api_key(configuration, binding)?;
        if network_destination(configuration).as_ref() != Some(approved_destination) {
            return Err(ModelCredentialReleaseError::DestinationMismatch);
        }
        let mapping = self
            .0
            .get(pinned_binding)
            .filter(|mapping| {
                mapping.secret_ref.id == secret_ref.value
                    && matches_digest(
                        connection.configuration_digest.as_option(),
                        &mapping.configuration_digest,
                    )
                    && matches_digest(binding.configuration_digest.as_option(), &mapping.binding_digest)
            })
            .ok_or(ModelCredentialReleaseError::MissingMapping)?;
        Ok(AuthorizedCredential { mapping, presentation })
    }
}

struct AuthorizedCredential<'a> {
    mapping: &'a ModelCredentialMapping,
    presentation: CredentialPresentation,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelCredentialMappingError {
    #[error("invalid custody secret reference")]
    InvalidSecretReference,
    #[error("duplicate model credential binding mapping")]
    DuplicateBinding,
    #[error("custody secret reference maps to more than one credential within its tenant")]
    ConflictingReference,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelCredentialReleaseError {
    #[error("invalid provider connection state")]
    InvalidState(#[from] ProviderConnectionValidationError),
    #[error("provider connection or credential binding is not eligible for this request")]
    IneligibleBinding,
    #[error("provider binding does not use a stored API key scheme supported for its provider and protocol")]
    UnsupportedAuthentication,
    #[error("approved destination differs from the provider connection endpoint")]
    DestinationMismatch,
    #[error("outbound request already supplies a credential or host header")]
    ConflictingRequestHeader,
    #[error("released credential cannot be used in a bearer authorization header")]
    InvalidBearerHeader,
    #[error("released credential cannot be used in an x-api-key header")]
    InvalidApiKeyHeader,
    #[error("released credential cannot be used in an x-goog-api-key header")]
    InvalidGoogleApiKeyHeader,
    #[error("released credential cannot be used in a Splunk HEC authorization header")]
    InvalidHecHeader,
    #[error("released credential expired before provider request send")]
    RequestExpired,
    #[error("no credential mapping matches the admitted provider connection and binding")]
    MissingMapping,
    #[error("the custody credential does not match the validated identity or version")]
    CredentialPinMismatch,
    #[error("provider validation requires a separate custody runtime service")]
    SharedValidationRuntime,
    #[error("credential custody release failed")]
    Custody(#[from] ReleaseError),
}

/// One host-approved outbound request with a bounded credential hold.
pub struct AuthorizedModelRequest<B> {
    request: Request<B>,
    hold_until: SystemTime,
    credential_version: Option<CredentialVersion>,
    credential_digest: Sha256Digest,
}

impl<B> AuthorizedModelRequest<B> {
    pub(super) const fn hold_until(&self) -> SystemTime {
        self.hold_until
    }

    #[cfg(test)]
    pub(super) fn test_request(request: Request<B>, hold_until: SystemTime) -> Self {
        Self {
            request,
            hold_until,
            credential_version: None,
            credential_digest: Sha256Digest::of(b"fixture"),
        }
    }

    pub const fn credential_version(&self) -> Option<CredentialVersion> {
        self.credential_version
    }

    pub fn credential_digest(&self) -> &Sha256Digest {
        &self.credential_digest
    }

    /// Add the required non-secret header owned by the admitted Anthropic
    /// Messages driver. Credential release rejects caller-supplied protocol
    /// headers before this method can be called.
    pub fn with_anthropic_version(mut self) -> Self {
        self.request.headers_mut().insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(super::anthropic::VERSION),
        );
        self
    }

    /// Consumes the request immediately before sending it with the host transport.
    pub fn into_request_at(self, now: SystemTime) -> Result<Request<B>, ModelCredentialReleaseError> {
        if now >= self.hold_until {
            return Err(ModelCredentialReleaseError::RequestExpired);
        }
        Ok(self.request)
    }
}

/// Uses the native secret exchange for one freshly admitted model request at a time.
pub struct ModelCredentialRelease<N, C> {
    mappings: ModelCredentialMappings,
    client: ReleaseClient<N, C>,
}

impl<N, C> ModelCredentialRelease<N, C>
where
    N: RequestClient,
    N::RequestError: 'static,
    C: EpochClock,
{
    pub fn new(mappings: ModelCredentialMappings, client: ReleaseClient<N, C>) -> Self {
        Self { mappings, client }
    }

    /// Applies the bound credential to the exact HTTPS request approved by the host.
    ///
    /// The host supplies the authenticated tenant and pinned binding, freshly read
    /// authoritative state, and the egress-approved URI. It owns request authorization,
    /// send/revocation fencing, and transport without redirect following.
    pub async fn authorize_request<B>(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
        correlation_id: AuditCorrelationId,
        request: Request<B>,
    ) -> Result<AuthorizedModelRequest<B>, ModelCredentialReleaseError> {
        self.authorize_for(
            pinned_binding,
            state,
            approved_uri,
            correlation_id,
            request,
            CredentialUse::Inference,
        )
        .await
    }

    pub async fn authorize_pinned_request<B>(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
        correlation_id: AuditCorrelationId,
        request: Request<B>,
        pin: (CredentialVersion, &Sha256Digest),
    ) -> Result<AuthorizedModelRequest<B>, ModelCredentialReleaseError> {
        self.authorize_for(
            pinned_binding,
            state,
            approved_uri,
            correlation_id,
            request,
            CredentialUse::Pinned(pin),
        )
        .await
    }

    async fn authorize_for<B>(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
        correlation_id: AuditCorrelationId,
        mut request: Request<B>,
        purpose: CredentialUse<'_>,
    ) -> Result<AuthorizedModelRequest<B>, ModelCredentialReleaseError> {
        if request.uri() != approved_uri {
            return Err(ModelCredentialReleaseError::DestinationMismatch);
        }
        let destination = request_destination(approved_uri).ok_or(ModelCredentialReleaseError::DestinationMismatch)?;
        if request.headers().contains_key(AUTHORIZATION)
            || request.headers().contains_key(HOST)
            || request.headers().contains_key(PROXY_AUTHORIZATION)
            || request.headers().contains_key("x-api-key")
            || request.headers().contains_key("x-goog-api-key")
            || request.headers().contains_key("cf-aig-authorization")
            || request.headers().contains_key("anthropic-version")
        {
            return Err(ModelCredentialReleaseError::ConflictingRequestHeader);
        }

        let (value, credential_digest, presentation) = self
            .release_for(pinned_binding, state, &destination, correlation_id, purpose)
            .await?;
        let mut header_value = presentation.header_value(value.value().as_str())?;
        header_value.set_sensitive(true);
        request.headers_mut().insert(presentation.header_name(), header_value);
        Ok(AuthorizedModelRequest {
            request,
            hold_until: value.hold_until(),
            credential_version: value.credential_version(),
            credential_digest,
        })
    }

    #[cfg(test)]
    pub(super) async fn release(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_destination: &ReleaseDestination,
        correlation_id: AuditCorrelationId,
    ) -> Result<ReleasedValue, ModelCredentialReleaseError> {
        self.release_for(
            pinned_binding,
            state,
            approved_destination,
            correlation_id,
            CredentialUse::Inference,
        )
        .await
        .map(|(value, _, _)| value)
    }

    async fn release_for(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_destination: &ReleaseDestination,
        correlation_id: AuditCorrelationId,
        purpose: CredentialUse<'_>,
    ) -> Result<(ReleasedValue, Sha256Digest, CredentialPresentation), ModelCredentialReleaseError> {
        let authorized = self
            .mappings
            .authorized_mapping(pinned_binding, state, approved_destination, purpose)?;
        let mapping = authorized.mapping;
        let presentation = authorized.presentation;
        let digest = credential_digest(&mapping.credential);
        let request = ReleaseRequest::new(
            pinned_binding.tenant.clone(),
            mapping.credential.clone(),
            approved_destination.clone(),
            presentation.location(),
            correlation_id,
        );
        let request = match purpose {
            CredentialUse::Pinned((version, expected_digest)) => {
                if &digest != expected_digest {
                    return Err(ModelCredentialReleaseError::CredentialPinMismatch);
                }
                request.requiring_static_version(Some(version))
            }
            CredentialUse::VersionedValidation => request.requiring_static_version(None),
            CredentialUse::Inference | CredentialUse::Validation => request,
        };
        let value = self.client.release(&request).await?;
        match purpose {
            CredentialUse::Pinned((version, _)) if value.credential_version() != Some(version) => {
                Err(ModelCredentialReleaseError::CredentialPinMismatch)
            }
            CredentialUse::VersionedValidation if value.credential_version().is_none() => {
                Err(ModelCredentialReleaseError::CredentialPinMismatch)
            }
            _ => Ok((value, digest, presentation)),
        }
    }
}

/// Authorizes a validation request using the pending, custodian-mapped bearer binding.
pub struct ModelCredentialValidation<N, C>(ModelCredentialRelease<N, C>);

impl<N, C> ModelCredentialValidation<N, C>
where
    N: RequestClient,
    N::RequestError: 'static,
    C: EpochClock,
{
    /// The custodian must authorize the validator's workload and runtime through
    /// its NATS permissions and release policy.
    pub fn new(
        mappings: ModelCredentialMappings,
        validator: ReleaseClient<N, C>,
        model_runtime: &RuntimeService,
    ) -> Result<Self, ModelCredentialReleaseError> {
        if validator.config().runtime_service() == model_runtime {
            return Err(ModelCredentialReleaseError::SharedValidationRuntime);
        }
        Ok(Self(ModelCredentialRelease::new(mappings, validator)))
    }

    /// Injects the released credential into one preflighted, bounded probe request.
    /// The host owns validation authority, probe bounds, and receipt issuance.
    pub async fn authorize_request<B>(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
        correlation_id: AuditCorrelationId,
        request: Request<B>,
    ) -> Result<AuthorizedModelRequest<B>, ModelCredentialReleaseError> {
        self.0
            .authorize_for(
                pinned_binding,
                state,
                approved_uri,
                correlation_id,
                request,
                CredentialUse::Validation,
            )
            .await
    }
    pub async fn authorize_versioned_request<B>(
        &self,
        pinned_binding: &ModelCredentialBinding,
        state: &ProviderConnectionState,
        approved_uri: &Uri,
        correlation_id: AuditCorrelationId,
        request: Request<B>,
    ) -> Result<AuthorizedModelRequest<B>, ModelCredentialReleaseError> {
        self.0
            .authorize_for(
                pinned_binding,
                state,
                approved_uri,
                correlation_id,
                request,
                CredentialUse::VersionedValidation,
            )
            .await
    }
}

pub(super) fn credential_digest(key: &CredentialKey) -> Sha256Digest {
    let owner = key.owner_id().as_str();
    let address = format!(
        "trogonai:model-access:credential:v1:{}:{owner}:{}",
        owner.len(),
        key.credential_id()
    );
    Sha256Digest::of(address.as_bytes())
}

#[derive(Clone, Copy)]
enum CredentialUse<'a> {
    Inference,
    Validation,
    Pinned((CredentialVersion, &'a Sha256Digest)),
    VersionedValidation,
}

impl CredentialUse<'_> {
    fn lifecycles(
        self,
    ) -> (
        v1alpha1::ProviderConnectionLifecycle,
        v1alpha1::CredentialBindingLifecycle,
    ) {
        match self {
            Self::Inference | Self::Pinned(_) => (
                v1alpha1::ProviderConnectionLifecycle::Active,
                v1alpha1::CredentialBindingLifecycle::Active,
            ),
            Self::Validation | Self::VersionedValidation => (
                v1alpha1::ProviderConnectionLifecycle::Pending,
                v1alpha1::CredentialBindingLifecycle::Pending,
            ),
        }
    }
}

#[derive(Clone, Copy)]
enum CredentialPresentation {
    Bearer,
    XApiKey,
    XGoogApiKey,
    HecToken,
}

impl CredentialPresentation {
    fn location(self) -> InjectionLocation {
        InjectionLocation::Header(self.header_name().as_str().to_owned())
    }

    fn header_name(self) -> HeaderName {
        HeaderName::from_static(match self {
            Self::Bearer => "authorization",
            Self::XApiKey => "x-api-key",
            Self::XGoogApiKey => "x-goog-api-key",
            Self::HecToken => "authorization",
        })
    }

    fn header_value(self, value: &str) -> Result<HeaderValue, ModelCredentialReleaseError> {
        // Enrollment accepts only these bytes. `HeaderValue` alone would also pass blank
        // or padded material, which reaches the provider as a missing or altered key.
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(self.invalid_header());
        }
        match self {
            Self::Bearer => HeaderValue::try_from(format!("Bearer {value}")),
            Self::XApiKey | Self::XGoogApiKey => HeaderValue::try_from(value),
            Self::HecToken => HeaderValue::try_from(format!("Splunk {value}")),
        }
        .map_err(|_| self.invalid_header())
    }

    fn invalid_header(self) -> ModelCredentialReleaseError {
        match self {
            Self::Bearer => ModelCredentialReleaseError::InvalidBearerHeader,
            Self::XApiKey => ModelCredentialReleaseError::InvalidApiKeyHeader,
            Self::XGoogApiKey => ModelCredentialReleaseError::InvalidGoogleApiKeyHeader,
            Self::HecToken => ModelCredentialReleaseError::InvalidHecHeader,
        }
    }
}

fn stored_api_key<'a>(
    configuration: &v1alpha1::ProviderConnectionConfiguration,
    binding: &'a v1alpha1::CredentialBinding,
) -> Result<(&'a v1alpha1::SecretRef, CredentialPresentation), ModelCredentialReleaseError> {
    if configuration.access_scope.as_known() != Some(v1alpha1::ProviderAccessScope::Managed) {
        return Err(ModelCredentialReleaseError::UnsupportedAuthentication);
    }
    let Some(v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(authentication)) = binding
        .configuration
        .as_option()
        .and_then(|configuration| configuration.authentication.as_ref())
    else {
        return Err(ModelCredentialReleaseError::UnsupportedAuthentication);
    };
    let scheme = authentication.authorization.as_known();
    let presentation = match scheme {
        Some(v1alpha1::AuthorizationScheme::BearerToken) => CredentialPresentation::Bearer,
        Some(v1alpha1::AuthorizationScheme::XApiKey) => CredentialPresentation::XApiKey,
        Some(v1alpha1::AuthorizationScheme::XGoogApiKey) => CredentialPresentation::XGoogApiKey,
        Some(v1alpha1::AuthorizationScheme::HecToken) => CredentialPresentation::HecToken,
        // Cloudflare AI Gateway lands here: one secret cannot name both the gateway token
        // and the provider key, so it has no presentation.
        _ => return Err(ModelCredentialReleaseError::UnsupportedAuthentication),
    };
    // HEC has no reviewed route to match. Custody inventory and route admission refuse it.
    let has_reviewed_routes = matches!(
        presentation,
        CredentialPresentation::Bearer | CredentialPresentation::XApiKey | CredentialPresentation::XGoogApiKey
    );
    if has_reviewed_routes && !configuration_supports_scheme(configuration, scheme) {
        return Err(ModelCredentialReleaseError::UnsupportedAuthentication);
    }
    if names_vertex_protocol(configuration) {
        return Err(ModelCredentialReleaseError::UnsupportedAuthentication);
    }
    let secret_ref = authentication
        .secret_ref
        .as_option()
        .ok_or(ModelCredentialReleaseError::UnsupportedAuthentication)?;
    Ok((secret_ref, presentation))
}

/// Vertex has no reviewed route, so no scheme releases a key for it.
fn names_vertex_protocol(configuration: &v1alpha1::ProviderConnectionConfiguration) -> bool {
    configuration.supported_protocols.iter().any(|protocol| {
        matches!(
            protocol.as_known(),
            Some(v1alpha1::ProviderProtocol::GoogleGenerateContent | v1alpha1::ProviderProtocol::GoogleRawPredict)
        )
    })
}

fn network_destination(configuration: &v1alpha1::ProviderConnectionConfiguration) -> Option<ReleaseDestination> {
    let Some(v1alpha1::provider_endpoint::Endpoint::Network(endpoint)) =
        configuration.endpoint.as_option()?.endpoint.as_ref()
    else {
        return None;
    };
    https_destination(&endpoint.base_url)
}

fn request_destination(uri: &Uri) -> Option<ReleaseDestination> {
    let authority = uri.authority()?;
    if authority.as_str().contains('@') {
        return None;
    }
    // Compare the URI's own host with the URL parser's interpretation, since
    // the transport receives the original URI.
    let host = ReleaseHost::new(authority.host()).ok()?;
    let destination = https_destination(&uri.to_string())?;
    (destination.host() == host.as_str()).then_some(destination)
}

fn https_destination(value: &str) -> Option<ReleaseDestination> {
    let url = url::Url::parse(value).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let host = ReleaseHost::new(url.host_str()?).ok()?;
    let port = NonZeroU16::new(url.port_or_known_default()?)?;
    Some(ReleaseDestination::new(&host, port))
}

fn matches_digest(actual: Option<&Digest>, expected: &Sha256Digest) -> bool {
    actual
        .and_then(|digest| Sha256Digest::from_digest(digest).ok())
        .is_some_and(|digest| &digest == expected)
}
