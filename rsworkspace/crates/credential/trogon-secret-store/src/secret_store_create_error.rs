#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SecretStoreCreateError {
    #[error("the credential key already has a version")]
    AlreadyExists,
    /// The store may have committed the write before the acknowledgement was lost.
    #[error("the secret store could not confirm creation of the credential")]
    Unavailable,
}
