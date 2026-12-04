#[derive(Debug, thiserror::Error)]
pub enum K8sDispatchError {
    #[error(transparent)]
    Ledger(#[from] trogon_sandbox_protocol::AttemptLedgerError),
    #[error(transparent)]
    Store(#[from] rusqlite::Error),
    #[error(transparent)]
    Encoding(#[from] serde_json::Error),
    #[error(transparent)]
    Tenant(#[from] trogon_sandbox_contract::TenantIdError),
    #[error(transparent)]
    Token(#[from] uuid::Error),
    #[error(transparent)]
    Receipt(#[from] trogon_sandbox_providers::K8sOwnershipError),
    #[error("dispatch storage belongs to a different Kubernetes namespace")]
    Namespace,
    #[error("the Kubernetes allocation does not belong to this assignment")]
    Foreign,
}
