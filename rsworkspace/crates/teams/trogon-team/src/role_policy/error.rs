/// Rejected role-policy command or event that cannot follow the preceding history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RolePolicyError {
    #[error("incomplete role-policy scope")]
    InvalidScope,
    #[error("role-policy scope differs from the stream")]
    WrongStream,
    #[error("missing or empty role-policy identifier")]
    InvalidId,
    #[error("agent revision must be positive")]
    InvalidAgentRevision,
    #[error("role ceiling has not been published")]
    MissingCeiling,
    #[error("role ceiling was already published")]
    AlreadyBound,
    #[error("role ceiling was revoked")]
    CeilingRevoked,
    #[error("operator role grant is already present")]
    GrantPresent,
    #[error("operator role grant is missing")]
    MissingGrant,
    #[error("requested roles or capabilities exceed the ceiling")]
    AboveCeiling,
    #[error("requested change elevates beyond the live grant")]
    Elevation,
    #[error("policy issuer and operator identities must be distinct")]
    IdentityConflict,
    #[error("caller is not the policy issuer for this ceiling")]
    WrongIssuer,
    #[error("expiry must be after the supplied clock and within the ceiling")]
    InvalidExpiry,
    #[error("role-policy revision changed")]
    StaleRevision,
    #[error("invalid role-policy revision")]
    InvalidRevision,
    #[error("role-policy event diverges from the canonical decision")]
    EventMismatch,
    #[error("invalid role-policy snapshot")]
    InvalidSnapshot,
    #[error("role-policy history limit reached")]
    HistoryLimit,
}
