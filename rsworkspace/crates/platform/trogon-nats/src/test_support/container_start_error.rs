use testcontainers_modules::testcontainers::TestcontainersError;

/// A container start that failed for good, after every attempt [`super::start_tied`] makes.
#[derive(Debug, thiserror::Error)]
#[error("start test container (attempts made: {attempts}): {source}")]
pub struct ContainerStartError {
    pub(super) attempts: u32,
    /// What the last attempt met.
    pub(super) source: TestcontainersError,
}
