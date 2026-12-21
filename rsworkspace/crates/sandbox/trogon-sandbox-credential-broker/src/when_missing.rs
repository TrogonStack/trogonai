/// What a committed-policy write does for a lease that has no committed policy.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WhenMissing {
    /// Commit revision 1.
    Create,
    /// Refuse with [`crate::PolicyStoreError::NotCommitted`].
    Refuse,
}
