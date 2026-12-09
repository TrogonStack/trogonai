use trogon_secret_store::TokenSetStoreError;

/// Why custody could not produce material for an admitted acquisition.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BrokerMaterialError {
    #[error("the credential binding is not available")]
    BindingUnavailable,
    #[error("the credential use is denied")]
    Denied,
    #[error("the tenant key refused this use")]
    KeyDenied,
    #[error("the credential material is unavailable")]
    Unavailable,
    #[error("the credential is unusable until the user reconnects")]
    ReconnectRequired,
    #[error("a refresh is already unsettled for this credential")]
    RefreshPending,
    #[error("the credential material failed its integrity checks")]
    IntegrityFailure,
    #[error("the credential generation is stale")]
    StaleGeneration,
    #[error("the recipient is not the registered recipient")]
    RecipientMismatch,
    #[error("the stored access credential needs a refresh")]
    RefreshRequired,
    #[error("the stored credential material is malformed")]
    MalformedMaterial,
    #[error("the custody material integration failed")]
    Internal,
}

impl From<TokenSetStoreError> for BrokerMaterialError {
    fn from(error: TokenSetStoreError) -> Self {
        match error {
            TokenSetStoreError::Missing { .. }
            | TokenSetStoreError::VersionMissing { .. }
            | TokenSetStoreError::Unreadable { .. } => Self::Denied,
            TokenSetStoreError::BackendUnavailable { .. } => Self::Unavailable,
        }
    }
}
