use buffa::MessageField;
use trogonai_proto::secrets::exchange::v1alpha1::{ResolveFailure, ResolveFailureCategory};

/// Why the attempt-scoped identity-probe resolve failed.
///
/// Unknown attempts, unauthorized callers, wrong stage versions and closed
/// stages all collapse to [`Self::Denied`] so the reply does not reveal which
/// part of the authorization was missing. Unavailability stays distinct from
/// denial, as ADR#0030 Decision 6 requires.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StagedProbeAccessError {
    #[error("the staged probe caller or authorization is not admitted")]
    Denied,
    #[error("the tenant key refused the staged material")]
    KeyDenied,
    #[error("required staged probe authority is unavailable: {0}")]
    Unavailable(&'static str),
    #[error("staged probe material failed its integrity checks")]
    Integrity,
    #[error("staged probe access is throttled")]
    Throttled,
    #[error("staged probe access failed internally: {0}")]
    Internal(String),
}

impl StagedProbeAccessError {
    pub fn failure(&self) -> ResolveFailure {
        let category = match self {
            Self::Denied => ResolveFailureCategory::Denied,
            Self::KeyDenied => ResolveFailureCategory::KeyDenied,
            Self::Unavailable(_) => ResolveFailureCategory::Unavailable,
            Self::Integrity => ResolveFailureCategory::IntegrityFailure,
            Self::Throttled => ResolveFailureCategory::Throttled,
            Self::Internal(_) => ResolveFailureCategory::Internal,
        };
        ResolveFailure {
            category: category.into(),
            retry_after: MessageField::none(),
        }
    }
}
