/// Who paused a sandbox, so a thaw never resumes a pause somebody else owns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PauseOwnership {
    Unowned,
    /// Manual intent blocks authority thaw even when the native effect is uncertain.
    ManualPending,
    /// The worker received a successful native reply to its own manual pause.
    Manual,
    AuthorityPending,
    Authority,
}

impl PauseOwnership {
    pub(crate) fn is_manual(self) -> bool {
        matches!(self, Self::ManualPending | Self::Manual)
    }

    pub(crate) fn is_authority(self) -> bool {
        matches!(self, Self::AuthorityPending | Self::Authority)
    }
}
