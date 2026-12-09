/// Why deleting a registry artifact failed.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactDeleteError {
    #[error("registry artifact delete failed: {0}")]
    Registry(#[from] trogon_sandbox_oci::OciError),
}

impl ArtifactDeleteError {
    /// Whether the registry may still apply the delete: it was sent but no answer came back.
    pub fn may_have_applied(&self) -> bool {
        matches!(self, Self::Registry(trogon_sandbox_oci::OciError::Unanswered(_)))
    }

    /// Whether the delete failed only for now, so trying again later may succeed.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Registry(error) if error.is_transient())
    }
}
