use trogon_peer_service::PeerPortError;

#[derive(Debug, thiserror::Error)]
pub enum PeerVaultError {
    #[error("peer vault tenant is invalid")]
    Tenant,
    #[error("peer vault bucket has incompatible retention or isolation")]
    Profile,
    #[error("peer vault cryptographic material was rejected")]
    Crypto,
    #[error("peer vault JetStream bucket failed")]
    Bucket(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl PeerVaultError {
    pub(super) fn bucket(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Bucket(Box::new(error))
    }

    pub(super) fn into_port(self) -> PeerPortError {
        match self {
            Self::Tenant | Self::Crypto | Self::Profile => PeerPortError::Integrity,
            Self::Bucket(source) => PeerPortError::Backend(source),
        }
    }
}
