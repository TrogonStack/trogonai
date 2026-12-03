/// Why a composed component could not be published.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// The registry host and repository do not form an image reference.
    #[error("{0:?} is not a valid image reference")]
    Reference(String),
    /// The image config could not be encoded.
    #[error("failed to encode the image config: {0}")]
    Config(serde_json::Error),
    /// The registry refused the push or could not be reached.
    #[error("pushing to the registry failed: {0}")]
    Push(oci_client::errors::OciDistributionError),
    /// The pushed manifest's digest could not be read back.
    #[error("reading the pushed manifest digest failed: {0}")]
    Digest(oci_client::errors::OciDistributionError),
}
