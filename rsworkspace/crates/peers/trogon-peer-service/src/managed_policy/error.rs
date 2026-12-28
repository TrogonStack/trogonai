/// Construction failure for a request-scoped managed peer permit.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManagedPeerPolicyError {
    #[error("visible peer list contains a duplicate peer id")]
    DuplicateVisiblePeer,
}
