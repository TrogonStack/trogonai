use trogon_sandbox_contract::TokenError;
use trogon_sandbox_cosign::CosignError;
use trogon_sandbox_oci::RegistryHostError;
use trogon_sandbox_protocol::NatsConnectError as ConnectError;
use trogon_sandbox_providers::K8sProviderError;

use crate::{K8sWorkerError, WorkerError};

/// Why the worker process could not serve.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The NATS server could not be reached.
    #[error("failed to connect to NATS at {url}: {source}")]
    Connect {
        url: String,
        #[source]
        source: ConnectError,
    },
    /// The worker identity was rejected as a worker id.
    #[error(transparent)]
    WorkerId(#[from] TokenError),
    /// An insecure registry is not a registry host.
    #[error(transparent)]
    Registry(#[from] RegistryHostError),
    /// The OCI client could not be built.
    #[error("failed to open the OCI client: {0}")]
    Oci(#[from] trogon_sandbox_oci::OciError),
    /// The Kubernetes client could not be built.
    #[error("failed to build the Kubernetes provider: {0}")]
    Provider(#[from] K8sProviderError),
    /// The Cosign public key could not be loaded.
    #[error("failed to load the Cosign public key: {0}")]
    Cosign(#[from] CosignError),
    /// Leases could not be recovered from the cluster.
    /// Boxed because a whole `K8sWorkerError` would push `ServeError` past clippy's large-error limit.
    #[error("failed to recover leases from the cluster: {0}")]
    Recovery(#[source] Box<K8sWorkerError>),
    /// The worker loop failed.
    #[error(transparent)]
    Worker(#[from] WorkerError),
}

impl From<K8sWorkerError> for ServeError {
    fn from(error: K8sWorkerError) -> Self {
        Self::Recovery(Box::new(error))
    }
}

#[cfg(test)]
mod tests;
