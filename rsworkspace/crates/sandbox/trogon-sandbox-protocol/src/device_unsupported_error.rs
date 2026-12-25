use trogon_sandbox_contract::ProviderKind;

/// A lease asked for a device on a provider that cannot serve devices.
#[derive(Debug, Clone, Copy, Eq, PartialEq, thiserror::Error)]
#[error("device is not supported on the {provider:?} provider")]
pub struct DeviceUnsupportedError {
    provider: ProviderKind,
}

impl DeviceUnsupportedError {
    pub(crate) fn new(provider: ProviderKind) -> Self {
        Self { provider }
    }

    /// The provider that refused.
    pub fn provider(&self) -> ProviderKind {
        self.provider
    }
}
