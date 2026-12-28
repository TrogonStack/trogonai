use trogon_sandbox_contract::DomainPatternError;

/// The text is not an [`AllowHost`](crate::allow_host::AllowHost).
#[derive(Debug, thiserror::Error)]
pub(crate) enum AllowHostError {
    #[error(transparent)]
    Pattern(#[from] DomainPatternError),
    #[error("give a host name without a port, and no address")]
    NotAName,
}
