//! The one binding authentication that managed execution accepts, and why each other one is refused.

use trogonai_proto::model_access::provider_connections::v1alpha1;
use v1alpha1::credential_binding_configuration::Authentication;
use v1alpha1::gateway_authentication::Mode;

/// A binding authentication that the contract records and no driver executes.
///
/// Refusing by name keeps a connection without a stored key from being served
/// with a platform-held one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RefusedAuthenticationError {
    #[error("the credential binding declares no authentication")]
    Unspecified,
    #[error("deployment-local no-authentication has no deployment endpoint resolver or driver")]
    DeploymentNoCredential,
    #[error("gateway configured-key authentication is outside managed execution")]
    GatewayConfiguredKey,
    #[error("gateway override-key authentication is outside managed execution")]
    GatewayOverrideKey,
    #[error("gateway passthrough has no ingress that accepts a caller credential")]
    GatewayPassthrough,
    #[error("gateway no-authentication has no approved endpoint or driver")]
    GatewayNoAuthentication,
    #[error("gateway authentication declares no mode")]
    GatewayModeUnspecified,
}

/// Returns the stored API key of a binding, or the reason its authentication is refused.
pub fn executable_authentication(
    configuration: Option<&v1alpha1::CredentialBindingConfiguration>,
) -> Result<&v1alpha1::StoredApiKeyAuthentication, RefusedAuthenticationError> {
    match configuration.and_then(|configuration| configuration.authentication.as_ref()) {
        Some(Authentication::StoredApiKey(stored)) => Ok(stored),
        Some(Authentication::DeploymentNoCredential(_)) => Err(RefusedAuthenticationError::DeploymentNoCredential),
        Some(Authentication::Gateway(gateway)) => Err(match gateway.mode.as_ref() {
            Some(Mode::ConfiguredKey(_)) => RefusedAuthenticationError::GatewayConfiguredKey,
            Some(Mode::OverrideKey(_)) => RefusedAuthenticationError::GatewayOverrideKey,
            Some(Mode::Passthrough(_)) => RefusedAuthenticationError::GatewayPassthrough,
            Some(Mode::NoAuthentication(_)) => RefusedAuthenticationError::GatewayNoAuthentication,
            None => RefusedAuthenticationError::GatewayModeUnspecified,
        }),
        None => Err(RefusedAuthenticationError::Unspecified),
    }
}

#[cfg(test)]
mod tests;
