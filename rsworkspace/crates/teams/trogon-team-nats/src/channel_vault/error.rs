#[derive(Debug, thiserror::Error)]
pub enum ChannelVaultError {
    #[error("channel vault tenant is invalid")]
    Tenant,
    #[error("channel vault bucket has incompatible retention or isolation")]
    Profile,
    #[error("channel vault cryptographic material was rejected")]
    Crypto,
    #[error("channel vault plaintext exceeds the sealed payload bound")]
    Bound,
    #[error("channel vault write conflicts with a different sealed payload")]
    Conflict,
    #[error("channel vault denied access outside the sealed tenant scope")]
    Denied,
    #[error("channel vault sealed payload is missing")]
    Missing,
    #[error("channel vault sealed payload failed integrity checks")]
    Integrity,
    #[error("channel vault JetStream bucket failed")]
    Bucket(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl ChannelVaultError {
    pub(super) fn bucket(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Bucket(Box::new(error))
    }
}
