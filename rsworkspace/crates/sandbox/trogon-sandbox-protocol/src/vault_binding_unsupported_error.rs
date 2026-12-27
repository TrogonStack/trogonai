use trogon_sandbox_contract::ProviderKind;

/// A lease asked for an Agent Vault runtime binding on a path where the egress proxy cannot substitute the secret, so
/// it is refused instead of running without the binding.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("an Agent Vault runtime binding is not supported on the {provider:?} provider: {reason}")]
pub struct VaultBindingUnsupportedError {
    provider: ProviderKind,
    reason: &'static str,
}

impl VaultBindingUnsupportedError {
    pub(crate) fn new(provider: ProviderKind, reason: &'static str) -> Self {
        Self { provider, reason }
    }

    /// The provider that refused.
    pub fn provider(&self) -> ProviderKind {
        self.provider
    }

    /// What the path lacks.
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}
