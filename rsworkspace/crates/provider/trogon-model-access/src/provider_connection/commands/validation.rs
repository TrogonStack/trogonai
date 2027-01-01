use std::collections::HashSet;

use buffa::Message;
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1 as agents_v1alpha1;
use trogonai_model_access_proto::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::domain::{CredentialBindingId, ProviderConnectionId, Sha256Digest, Sha256DigestError};
use super::wire::{ConfigurationWireError, validate_wire};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderConnectionValidationError {
    #[error("provider connection id is missing or empty")]
    MissingConnectionId,
    #[error("credential binding id is missing or empty")]
    MissingBindingId,
    #[error("registration is missing")]
    MissingRegistration,
    #[error("configuration is missing")]
    MissingConfiguration,
    #[error("configuration bytes are missing")]
    MissingConfigurationBytes,
    #[error("configuration digest is missing")]
    MissingConfigurationDigest,
    #[error("configuration digest is invalid: {0}")]
    InvalidConfigurationDigest(#[source] Sha256DigestError),
    #[error("configuration bytes do not match the configuration digest")]
    ConfigurationDigestMismatch,
    #[error("configuration bytes are not valid protobuf")]
    InvalidConfigurationBytes,
    #[error("configuration wire format is invalid: {0}")]
    InvalidConfigurationWire(#[source] ConfigurationWireError),
    #[error("binding configuration wire format is invalid: {0}")]
    InvalidBindingConfigurationWire(#[source] ConfigurationWireError),
    #[error("configuration bytes do not match the typed configuration")]
    ConfigurationProjectionMismatch,
    #[error("parent node id is missing or empty")]
    MissingParent,
    #[error("provider id is missing or empty")]
    MissingProviderId,
    #[error("endpoint is missing")]
    MissingEndpoint,
    #[error("network endpoint must be a credential-free https URL without query or fragment")]
    InvalidNetworkEndpoint,
    #[error("deployment-local endpoint id is missing or empty")]
    MissingDeploymentEndpointId,
    #[error("access scope is unspecified or unknown: {value}")]
    InvalidAccessScope { value: i32 },
    #[error("at least one allowed model is required")]
    MissingAllowedModels,
    #[error("provider model identifier is missing or empty")]
    MissingModelIdentifier,
    #[error("duplicate provider model identifier: {identifier}")]
    DuplicateModelIdentifier { identifier: String },
    #[error("managed offerings require exact catalog pins")]
    MissingCatalogPin,
    #[error("catalog model version reference is missing")]
    MissingCatalogVersionRef,
    #[error("catalog model id is missing or empty")]
    MissingCatalogModelId,
    #[error("catalog version is missing or empty")]
    MissingCatalogVersion,
    #[error("catalog definition digest is missing")]
    MissingCatalogDefinitionDigest,
    #[error("catalog definition digest is invalid: {0}")]
    InvalidCatalogDefinitionDigest(#[source] Sha256DigestError),
    #[error("provider revision must not be empty when present")]
    EmptyProviderRevision,
    #[error("at least one supported protocol is required")]
    MissingSupportedProtocols,
    #[error("duplicate provider protocol: {value}")]
    DuplicateProtocol { value: i32 },
    #[error("provider protocol is unspecified or unknown: {value}")]
    InvalidProtocol { value: i32 },
    #[error("provider subject must not be empty when present")]
    EmptyProviderSubject,
    #[error("OpenAI output limit field is unspecified or unknown: {value}")]
    InvalidOpenAiOutputLimitField { value: i32 },
    #[error("output-limit selection requires an OpenAI protocol")]
    OutputLimitRequiresOpenAi,
    #[error("contract version must be \"1\", got {version:?}")]
    UnsupportedContractVersion { version: String },
    #[error("initial binding is missing")]
    MissingInitialBinding,
    #[error("binding configuration is missing")]
    MissingBindingConfiguration,
    #[error("binding configuration bytes are missing")]
    MissingBindingConfigurationBytes,
    #[error("binding configuration digest is missing")]
    MissingBindingConfigurationDigest,
    #[error("binding configuration digest is invalid: {0}")]
    InvalidBindingConfigurationDigest(#[source] Sha256DigestError),
    #[error("binding configuration bytes do not match the binding configuration digest")]
    BindingConfigurationDigestMismatch,
    #[error("binding configuration bytes are not valid protobuf")]
    InvalidBindingConfigurationBytes,
    #[error("binding configuration bytes do not match the typed binding configuration")]
    BindingConfigurationProjectionMismatch,
    #[error("authentication is missing")]
    MissingAuthentication,
    #[error("stored API key secret reference is missing or empty")]
    MissingSecretRef,
    #[error("authorization scheme is unspecified or unknown: {value}")]
    InvalidAuthorizationScheme { value: i32 },
    #[error("gateway mode is missing")]
    MissingGatewayMode,
    #[error("configured and override key modes require authorization")]
    GatewayKeyRequiresAuthorization,
    #[error("gateway configured key secret reference must not be empty when present")]
    EmptyConfiguredKeySecretRef,
    #[error("gateway override key secret reference is missing or empty")]
    MissingOverrideKeySecretRef,
    #[error("profile is missing")]
    MissingProfile,
    #[error("routing policy is missing")]
    MissingRoutingPolicy,
    #[error("routing eligibility is unspecified or unknown: {value}")]
    InvalidRoutingEligibility { value: i32 },
    #[error("binding authentication does not match connection scope or endpoint")]
    BindingScopeMismatch,
    #[error("provider connection state is missing")]
    MissingState,
    #[error("provider connection lifecycle is unspecified or unknown: {value}")]
    InvalidConnectionLifecycle { value: i32 },
    #[error("credential binding lifecycle is unspecified or unknown: {value}")]
    InvalidBindingLifecycle { value: i32 },
    #[error("connection has no bindings")]
    MissingBindings,
    #[error("binding identities must be unique")]
    DuplicateBindingIdentity,
    #[error("at most one binding may be active")]
    MultipleActiveBindings,
    #[error("pending connection must have exactly one pending binding")]
    InvalidPendingBindings,
    #[error("non-pending connection cannot have pending bindings")]
    UnexpectedPendingBinding,
    #[error("revoked connection must have only revoked bindings")]
    InvalidRevokedBindings,
    #[error("binding is missing")]
    MissingBinding,
}

pub(crate) fn validate_registration(
    registration: &v1alpha1::ProviderConnectionRegistration,
) -> Result<(), ProviderConnectionValidationError> {
    validate_connection_id(registration.id.as_option())?;
    let configuration = registration
        .configuration
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingConfiguration)?;
    validate_configuration(configuration)?;
    validate_configuration_digest_and_bytes(
        registration.configuration_digest.as_option(),
        &registration.configuration_bytes,
        configuration,
    )?;

    let binding = registration
        .initial_binding
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingInitialBinding)?;
    validate_binding(binding)?;
    let binding_configuration = binding
        .configuration
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingBindingConfiguration)?;
    validate_binding_scope(configuration, binding_configuration)?;

    registration
        .profile
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingProfile)?;
    let routing_policy = registration
        .routing_policy
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingRoutingPolicy)?;
    validate_routing_policy(routing_policy)?;
    Ok(())
}

pub(crate) fn validate_configuration(
    configuration: &v1alpha1::ProviderConnectionConfiguration,
) -> Result<(), ProviderConnectionValidationError> {
    let parent = configuration
        .parent
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingParent)?;
    if parent.value.is_empty() {
        return Err(ProviderConnectionValidationError::MissingParent);
    }

    let provider = configuration
        .provider
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingProviderId)?;
    if provider.value.is_empty() {
        return Err(ProviderConnectionValidationError::MissingProviderId);
    }

    let endpoint = configuration
        .endpoint
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingEndpoint)?;
    validate_endpoint(endpoint)?;

    let access_scope = known_nonzero(
        configuration.access_scope.as_known(),
        configuration.access_scope.to_i32(),
        |value| ProviderConnectionValidationError::InvalidAccessScope { value },
    )?;

    if configuration.allowed_models.is_empty() {
        return Err(ProviderConnectionValidationError::MissingAllowedModels);
    }
    let mut model_identifiers = HashSet::new();
    for model in &configuration.allowed_models {
        let identifier = model
            .identifier
            .as_option()
            .ok_or(ProviderConnectionValidationError::MissingModelIdentifier)?;
        if identifier.value.is_empty() {
            return Err(ProviderConnectionValidationError::MissingModelIdentifier);
        }
        if !model_identifiers.insert(identifier.value.as_str()) {
            return Err(ProviderConnectionValidationError::DuplicateModelIdentifier {
                identifier: identifier.value.clone(),
            });
        }

        if let Some(revision) = &model.provider_revision
            && revision.is_empty()
        {
            return Err(ProviderConnectionValidationError::EmptyProviderRevision);
        }

        if let Some(catalog_pin) = model.catalog_pin.as_option() {
            validate_catalog_pin(catalog_pin)?;
        } else if access_scope == v1alpha1::ProviderAccessScope::Managed {
            return Err(ProviderConnectionValidationError::MissingCatalogPin);
        }
    }

    if configuration.supported_protocols.is_empty() {
        return Err(ProviderConnectionValidationError::MissingSupportedProtocols);
    }
    let mut protocols = HashSet::new();
    let mut has_openai_protocol = false;
    for protocol in &configuration.supported_protocols {
        let value = protocol.to_i32();
        let protocol = known_nonzero(protocol.as_known(), value, |value| {
            ProviderConnectionValidationError::InvalidProtocol { value }
        })?;
        if !protocols.insert(value) {
            return Err(ProviderConnectionValidationError::DuplicateProtocol { value });
        }
        has_openai_protocol |= matches!(
            protocol,
            v1alpha1::ProviderProtocol::OpenaiChatCompletions | v1alpha1::ProviderProtocol::OpenaiResponses
        );
    }

    if let Some(provider_subject) = configuration.provider_subject.as_option()
        && provider_subject.value.is_empty()
    {
        return Err(ProviderConnectionValidationError::EmptyProviderSubject);
    }

    if let Some(output_limit) = configuration.open_ai_output_limit_field {
        let value = output_limit.to_i32();
        known_nonzero(output_limit.as_known(), value, |value| {
            ProviderConnectionValidationError::InvalidOpenAiOutputLimitField { value }
        })?;
        if !has_openai_protocol {
            return Err(ProviderConnectionValidationError::OutputLimitRequiresOpenAi);
        }
    }

    if configuration.contract_version != "1" {
        return Err(ProviderConnectionValidationError::UnsupportedContractVersion {
            version: configuration.contract_version.clone(),
        });
    }
    Ok(())
}

fn validate_endpoint(endpoint: &v1alpha1::ProviderEndpoint) -> Result<(), ProviderConnectionValidationError> {
    match endpoint
        .endpoint
        .as_ref()
        .ok_or(ProviderConnectionValidationError::MissingEndpoint)?
    {
        v1alpha1::provider_endpoint::Endpoint::Network(network) => {
            if !is_valid_network_base_url(&network.base_url) {
                return Err(ProviderConnectionValidationError::InvalidNetworkEndpoint);
            }
        }
        v1alpha1::provider_endpoint::Endpoint::DeploymentLocal(local) => {
            if local.endpoint_id.is_empty() {
                return Err(ProviderConnectionValidationError::MissingDeploymentEndpointId);
            }
        }
    }
    Ok(())
}

fn is_valid_network_base_url(value: &str) -> bool {
    let Some(remainder) = value.strip_prefix("https://") else {
        return false;
    };
    // The URL parser drops an empty user-info delimiter during normalization.
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty()
        || authority.contains(['@', '\\'])
        || authority.bytes().any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return false;
    }

    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn validate_catalog_pin(pin: &v1alpha1::CatalogModelPin) -> Result<(), ProviderConnectionValidationError> {
    let version_ref = pin
        .version_ref
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingCatalogVersionRef)?;
    if version_ref.model_id.is_empty() {
        return Err(ProviderConnectionValidationError::MissingCatalogModelId);
    }
    if version_ref.version.is_empty() {
        return Err(ProviderConnectionValidationError::MissingCatalogVersion);
    }
    let definition_digest = pin
        .definition_digest
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingCatalogDefinitionDigest)?;
    Sha256Digest::from_digest(definition_digest)
        .map_err(ProviderConnectionValidationError::InvalidCatalogDefinitionDigest)?;
    Ok(())
}

fn validate_configuration_digest_and_bytes(
    digest: Option<&agents_v1alpha1::Digest>,
    bytes: &[u8],
    configuration: &v1alpha1::ProviderConnectionConfiguration,
) -> Result<Sha256Digest, ProviderConnectionValidationError> {
    if bytes.is_empty() {
        return Err(ProviderConnectionValidationError::MissingConfigurationBytes);
    }
    let digest = digest.ok_or(ProviderConnectionValidationError::MissingConfigurationDigest)?;
    let digest =
        Sha256Digest::from_digest(digest).map_err(ProviderConnectionValidationError::InvalidConfigurationDigest)?;
    if !digest.is_digest_of(bytes) {
        return Err(ProviderConnectionValidationError::ConfigurationDigestMismatch);
    }
    validate_wire::<v1alpha1::ProviderConnectionConfiguration>(bytes)
        .map_err(ProviderConnectionValidationError::InvalidConfigurationWire)?;
    let decoded = v1alpha1::ProviderConnectionConfiguration::decode_from_slice(bytes)
        .map_err(|_| ProviderConnectionValidationError::InvalidConfigurationBytes)?;
    if &decoded != configuration {
        return Err(ProviderConnectionValidationError::ConfigurationProjectionMismatch);
    }
    Ok(digest)
}

fn validate_binding(
    binding: &v1alpha1::CredentialBinding,
) -> Result<(CredentialBindingId, Sha256Digest), ProviderConnectionValidationError> {
    let id = validate_binding_id(binding.id.as_option())?;
    let configuration = binding
        .configuration
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingBindingConfiguration)?;
    validate_binding_configuration(configuration)?;
    let digest = validate_binding_digest_and_bytes(
        binding.configuration_digest.as_option(),
        &binding.configuration_bytes,
        configuration,
    )?;
    Ok((id, digest))
}

fn validate_binding_configuration(
    configuration: &v1alpha1::CredentialBindingConfiguration,
) -> Result<(), ProviderConnectionValidationError> {
    if configuration.contract_version != "1" {
        return Err(ProviderConnectionValidationError::UnsupportedContractVersion {
            version: configuration.contract_version.clone(),
        });
    }
    match configuration
        .authentication
        .as_ref()
        .ok_or(ProviderConnectionValidationError::MissingAuthentication)?
    {
        v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(stored) => {
            let secret_ref = stored
                .secret_ref
                .as_option()
                .ok_or(ProviderConnectionValidationError::MissingSecretRef)?;
            if secret_ref.value.is_empty() {
                return Err(ProviderConnectionValidationError::MissingSecretRef);
            }
            let value = stored.authorization.to_i32();
            known_nonzero(stored.authorization.as_known(), value, |value| {
                ProviderConnectionValidationError::InvalidAuthorizationScheme { value }
            })?;
        }
        v1alpha1::credential_binding_configuration::Authentication::DeploymentNoCredential(_) => {}
        v1alpha1::credential_binding_configuration::Authentication::Gateway(gateway) => {
            validate_gateway_authentication(gateway)?;
        }
    }
    Ok(())
}

fn validate_gateway_authentication(
    gateway: &v1alpha1::GatewayAuthentication,
) -> Result<(), ProviderConnectionValidationError> {
    let authorization = gateway
        .authorization
        .map(|value| {
            let raw = value.to_i32();
            known_nonzero(value.as_known(), raw, |value| {
                ProviderConnectionValidationError::InvalidAuthorizationScheme { value }
            })
        })
        .transpose()?;

    match gateway
        .mode
        .as_ref()
        .ok_or(ProviderConnectionValidationError::MissingGatewayMode)?
    {
        v1alpha1::gateway_authentication::Mode::ConfiguredKey(configured) => {
            if authorization.is_none() {
                return Err(ProviderConnectionValidationError::GatewayKeyRequiresAuthorization);
            }
            if let Some(secret_ref) = configured.secret_ref.as_option()
                && secret_ref.value.is_empty()
            {
                return Err(ProviderConnectionValidationError::EmptyConfiguredKeySecretRef);
            }
        }
        v1alpha1::gateway_authentication::Mode::OverrideKey(overridden) => {
            if authorization.is_none() {
                return Err(ProviderConnectionValidationError::GatewayKeyRequiresAuthorization);
            }
            let secret_ref = overridden
                .secret_ref
                .as_option()
                .ok_or(ProviderConnectionValidationError::MissingOverrideKeySecretRef)?;
            if secret_ref.value.is_empty() {
                return Err(ProviderConnectionValidationError::MissingOverrideKeySecretRef);
            }
        }
        v1alpha1::gateway_authentication::Mode::Passthrough(_)
        | v1alpha1::gateway_authentication::Mode::NoAuthentication(_) => {}
    }
    Ok(())
}

fn validate_binding_digest_and_bytes(
    digest: Option<&agents_v1alpha1::Digest>,
    bytes: &[u8],
    configuration: &v1alpha1::CredentialBindingConfiguration,
) -> Result<Sha256Digest, ProviderConnectionValidationError> {
    if bytes.is_empty() {
        return Err(ProviderConnectionValidationError::MissingBindingConfigurationBytes);
    }
    let digest = digest.ok_or(ProviderConnectionValidationError::MissingBindingConfigurationDigest)?;
    let digest = Sha256Digest::from_digest(digest)
        .map_err(ProviderConnectionValidationError::InvalidBindingConfigurationDigest)?;
    if !digest.is_digest_of(bytes) {
        return Err(ProviderConnectionValidationError::BindingConfigurationDigestMismatch);
    }
    validate_wire::<v1alpha1::CredentialBindingConfiguration>(bytes)
        .map_err(ProviderConnectionValidationError::InvalidBindingConfigurationWire)?;
    let decoded = v1alpha1::CredentialBindingConfiguration::decode_from_slice(bytes)
        .map_err(|_| ProviderConnectionValidationError::InvalidBindingConfigurationBytes)?;
    if &decoded != configuration {
        return Err(ProviderConnectionValidationError::BindingConfigurationProjectionMismatch);
    }
    Ok(digest)
}

fn validate_binding_scope(
    configuration: &v1alpha1::ProviderConnectionConfiguration,
    binding: &v1alpha1::CredentialBindingConfiguration,
) -> Result<(), ProviderConnectionValidationError> {
    let access_scope = configuration
        .access_scope
        .as_known()
        .ok_or(ProviderConnectionValidationError::InvalidAccessScope { value: 0 })?;
    let authentication = binding
        .authentication
        .as_ref()
        .ok_or(ProviderConnectionValidationError::MissingAuthentication)?;

    let compatible = match access_scope {
        v1alpha1::ProviderAccessScope::Managed => match authentication {
            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(_) => true,
            v1alpha1::credential_binding_configuration::Authentication::DeploymentNoCredential(_) => {
                matches!(
                    configuration
                        .endpoint
                        .as_option()
                        .and_then(|endpoint| endpoint.endpoint.as_ref()),
                    Some(v1alpha1::provider_endpoint::Endpoint::DeploymentLocal(_))
                )
            }
            v1alpha1::credential_binding_configuration::Authentication::Gateway(_) => false,
        },
        v1alpha1::ProviderAccessScope::GatewayOnly => {
            matches!(
                authentication,
                v1alpha1::credential_binding_configuration::Authentication::Gateway(_)
            )
        }
        v1alpha1::ProviderAccessScope::Unspecified => false,
    };

    if compatible {
        Ok(())
    } else {
        Err(ProviderConnectionValidationError::BindingScopeMismatch)
    }
}

fn validate_routing_policy(policy: &v1alpha1::ProviderRoutingPolicy) -> Result<(), ProviderConnectionValidationError> {
    let value = policy.eligibility.to_i32();
    known_nonzero(policy.eligibility.as_known(), value, |value| {
        ProviderConnectionValidationError::InvalidRoutingEligibility { value }
    })?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct RegisteredConnection {
    pub id: ProviderConnectionId,
    pub pending: Option<PendingBinding>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct PendingBinding {
    pub id: CredentialBindingId,
    pub configuration_digest: Sha256Digest,
    pub binding_digest: Sha256Digest,
}

pub(super) fn restore_connection(
    state: &state_v1::State,
) -> Result<Option<RegisteredConnection>, ProviderConnectionValidationError> {
    match state.state.as_ref() {
        None => Err(ProviderConnectionValidationError::MissingState),
        Some(state_v1::state::State::Missing(_)) => Ok(None),
        Some(state_v1::state::State::Present(connection)) => validate_present_connection(connection).map(Some),
    }
}

fn validate_present_connection(
    connection: &state_v1::ProviderConnection,
) -> Result<RegisteredConnection, ProviderConnectionValidationError> {
    let id = validate_connection_id(connection.id.as_option())?;
    let configuration = connection
        .configuration
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingConfiguration)?;
    validate_configuration(configuration)?;
    let configuration_digest = validate_configuration_digest_and_bytes(
        connection.configuration_digest.as_option(),
        &connection.configuration_bytes,
        configuration,
    )?;

    connection
        .profile
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingProfile)?;
    let routing_policy = connection
        .routing_policy
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingRoutingPolicy)?;
    validate_routing_policy(routing_policy)?;

    let lifecycle = known_nonzero(
        connection.lifecycle.as_known(),
        connection.lifecycle.to_i32(),
        |value| ProviderConnectionValidationError::InvalidConnectionLifecycle { value },
    )?;

    if connection.bindings.is_empty() {
        return Err(ProviderConnectionValidationError::MissingBindings);
    }

    let mut binding_ids = HashSet::new();
    let mut active_bindings = 0usize;
    let mut pending_binding = None;
    let mut revoked_bindings = 0usize;
    for binding_state in &connection.bindings {
        let binding = binding_state
            .binding
            .as_option()
            .ok_or(ProviderConnectionValidationError::MissingBinding)?;
        let parsed_binding = validate_binding(binding)?;
        let binding_configuration = binding
            .configuration
            .as_option()
            .ok_or(ProviderConnectionValidationError::MissingBindingConfiguration)?;
        validate_binding_scope(configuration, binding_configuration)?;

        let binding_lifecycle = known_nonzero(
            binding_state.lifecycle.as_known(),
            binding_state.lifecycle.to_i32(),
            |value| ProviderConnectionValidationError::InvalidBindingLifecycle { value },
        )?;
        match binding_lifecycle {
            v1alpha1::CredentialBindingLifecycle::Active => active_bindings += 1,
            v1alpha1::CredentialBindingLifecycle::Pending => pending_binding = Some(parsed_binding),
            v1alpha1::CredentialBindingLifecycle::Revoked => revoked_bindings += 1,
            v1alpha1::CredentialBindingLifecycle::Draining | v1alpha1::CredentialBindingLifecycle::Unspecified => {}
        }

        let binding_id = binding
            .id
            .as_option()
            .ok_or(ProviderConnectionValidationError::MissingBindingId)?;
        if !binding_ids.insert(binding_id.value.as_str()) {
            return Err(ProviderConnectionValidationError::DuplicateBindingIdentity);
        }
    }

    if active_bindings > 1 {
        return Err(ProviderConnectionValidationError::MultipleActiveBindings);
    }

    match lifecycle {
        v1alpha1::ProviderConnectionLifecycle::Pending => {
            if connection.bindings.len() != 1 || pending_binding.is_none() {
                return Err(ProviderConnectionValidationError::InvalidPendingBindings);
            }
        }
        v1alpha1::ProviderConnectionLifecycle::Active => {
            if pending_binding.is_some() {
                return Err(ProviderConnectionValidationError::UnexpectedPendingBinding);
            }
        }
        v1alpha1::ProviderConnectionLifecycle::Revoked => {
            if revoked_bindings != connection.bindings.len() {
                return Err(ProviderConnectionValidationError::InvalidRevokedBindings);
            }
        }
        v1alpha1::ProviderConnectionLifecycle::Unspecified => {
            return Err(ProviderConnectionValidationError::InvalidConnectionLifecycle { value: 0 });
        }
    }
    Ok(RegisteredConnection {
        id,
        pending: pending_binding.map(|(id, binding_digest)| PendingBinding {
            id,
            configuration_digest,
            binding_digest,
        }),
    })
}

fn validate_connection_id(
    id: Option<&v1alpha1::ProviderConnectionId>,
) -> Result<ProviderConnectionId, ProviderConnectionValidationError> {
    let id = id.ok_or(ProviderConnectionValidationError::MissingConnectionId)?;
    ProviderConnectionId::try_from(id).map_err(|_| ProviderConnectionValidationError::MissingConnectionId)
}

fn validate_binding_id(
    id: Option<&v1alpha1::CredentialBindingId>,
) -> Result<CredentialBindingId, ProviderConnectionValidationError> {
    let id = id.ok_or(ProviderConnectionValidationError::MissingBindingId)?;
    CredentialBindingId::try_from(id).map_err(|_| ProviderConnectionValidationError::MissingBindingId)
}

fn known_nonzero<T>(
    known: Option<T>,
    value: i32,
    invalid: impl FnOnce(i32) -> ProviderConnectionValidationError,
) -> Result<T, ProviderConnectionValidationError> {
    match known {
        Some(known) if value != 0 => Ok(known),
        _ => Err(invalid(value)),
    }
}
