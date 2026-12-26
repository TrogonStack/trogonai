//! The reviewed provider, protocol and authorization scheme combinations.

use trogonai_proto::model_access::provider_connections::v1alpha1;

/// Whether the configuration names one reviewed provider and protocol that accept the scheme.
pub fn configuration_supports_scheme(
    configuration: &v1alpha1::ProviderConnectionConfiguration,
    authorization: Option<v1alpha1::AuthorizationScheme>,
) -> bool {
    let [protocol] = configuration.supported_protocols.as_slice() else {
        return false;
    };
    configuration
        .provider
        .as_option()
        .zip(protocol.as_known())
        .is_some_and(|(provider, protocol)| managed_route_supports_scheme(&provider.value, protocol, authorization))
}

pub(super) fn managed_route_supports_scheme(
    provider: &str,
    protocol: v1alpha1::ProviderProtocol,
    authorization: Option<v1alpha1::AuthorizationScheme>,
) -> bool {
    matches!(
        (provider, protocol, authorization),
        (
            "openai",
            v1alpha1::ProviderProtocol::OpenaiResponses,
            Some(v1alpha1::AuthorizationScheme::BearerToken)
        ) | (
            "openai",
            v1alpha1::ProviderProtocol::OpenaiChatCompletions,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        ) | (
            "bedrock",
            v1alpha1::ProviderProtocol::BedrockConverse,
            Some(v1alpha1::AuthorizationScheme::BearerToken)
        ) | (
            "bedrock",
            v1alpha1::ProviderProtocol::BedrockModelInvoke,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        ) | (
            "anthropic",
            v1alpha1::ProviderProtocol::AnthropicMessages,
            Some(v1alpha1::AuthorizationScheme::XApiKey)
        ) | (
            "google-gemini",
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            Some(v1alpha1::AuthorizationScheme::XGoogApiKey),
        ) | (
            "google-vertex",
            v1alpha1::ProviderProtocol::GoogleGenerateContent,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        )
    )
}
