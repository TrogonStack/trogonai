//! Credential slots for configured providers declared in settings.

use std::borrow::Cow;

use trogonai_harness_types::ProviderId;

use crate::credential_types::missing_credential_message;

/// How one configured provider's credential is resolved at send time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfiguredCredentialSlot {
    /// No Authorization header is sent.
    None,
    /// Read the bearer token from this environment variable.
    Bearer {
        /// The variable name configured for the provider.
        env_var: String,
    },
    /// Read an API key from this environment variable, to be sent in a
    /// provider-specific key header and not as a bearer token.
    ApiKeyHeader {
        /// The variable name configured for the provider.
        env_var: String,
    },
}

/// Looks up configured-provider credential slots by provider label.
pub trait ConfiguredProviderCredentials: Send + Sync {
    /// Returns the credential slot for one configured provider label.
    fn credential_slot(&self, label: &str) -> Option<ConfiguredCredentialSlot>;
}

/// How to give `provider` its credential, when it is a configured provider
/// that reads one: the variable its definition names, or a key saved for it.
///
/// Names the variable and never reads it, so the text is safe to print.
#[must_use]
pub fn credential_remedy(provider: ProviderId, configured: &dyn ConfiguredProviderCredentials) -> Option<String> {
    if !matches!(provider, ProviderId::Configured(_)) {
        return None;
    }
    match configured.credential_slot(provider.label())? {
        ConfiguredCredentialSlot::None => None,
        ConfiguredCredentialSlot::Bearer { env_var } | ConfiguredCredentialSlot::ApiKeyHeader { env_var } => {
            Some(format!(
                "Set {env_var}, or save a key with trogonai-agent setup {}.",
                provider.label()
            ))
        }
    }
}

/// What the runtime says at the command line when `provider`'s route has no
/// credential.
///
/// A configured provider is named together with what it reads, because
/// signing in to the gateway would leave it no better off.
#[must_use]
pub fn missing_credential_help(
    provider: ProviderId,
    configured: &dyn ConfiguredProviderCredentials,
) -> Cow<'static, str> {
    match credential_remedy(provider, configured) {
        Some(remedy) => Cow::Owned(format!("Provider {} has no key. {remedy}", provider.label())),
        None => Cow::Borrowed(missing_credential_message(provider)),
    }
}

#[cfg(test)]
#[path = "configured_credentials_tests.rs"]
mod tests;
