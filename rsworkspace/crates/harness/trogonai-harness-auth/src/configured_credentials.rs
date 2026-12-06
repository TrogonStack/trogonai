//! Credential slots for configured providers declared in settings.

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
