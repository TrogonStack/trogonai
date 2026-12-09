#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SecretStoreCasError {
    #[error("the expected secret version is not current")]
    VersionConflict,
    #[error("the current secret version cannot be updated")]
    NotWritable,
    #[error("the secret does not require CAS with two retained versions")]
    StoragePolicy,
    #[error("the secret store was unavailable before sending the write")]
    Unavailable,
    #[error("the secret store did not confirm the outcome of the write")]
    OutcomeUnknown,
}
