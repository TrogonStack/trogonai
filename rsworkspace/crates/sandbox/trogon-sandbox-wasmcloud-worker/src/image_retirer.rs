use async_trait::async_trait;

use crate::{ImageRetireError, ImageRetireOutcome};

/// Removes what an attempt published, so the registry does not keep an image per attempt forever.
#[async_trait]
pub trait ImageRetirer: Send + Sync {
    /// Deletes every manifest of `repository`, which is private to one attempt. Idempotent: a
    /// repository with nothing in it is not an error.
    async fn retire(&self, repository: &str) -> Result<ImageRetireOutcome, ImageRetireError>;
}
