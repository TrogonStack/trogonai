//! Why a sign-in did not finish, and the reason the service records for it.

use trogon_agent_vault_domain::domain::UseFailureReason;

/// A typed refusal or failure of one sign-in. Variants carry only text that is
/// safe to log: origins, field names and protocol method names, never a URL
/// path or query, a username or a password.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FillFailure {
    /// The request was malformed. Nothing was done.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// The session names no browser page this worker may drive.
    #[error("unknown browser session")]
    UnknownSession,
    /// The browser could not be reached, or stopped answering.
    #[error("browser unavailable: {0}")]
    BrowserUnavailable(String),
    /// The page is not on the item's allowed origin. Nothing was typed and the
    /// secret was not read.
    #[error("the page is on {actual}, not the allowed origin {expected}")]
    OriginMismatch { expected: String, actual: String },
    /// The Secret Store has no readable secret, or could not be reached.
    #[error("the secret is unavailable")]
    SecretUnavailable,
    /// The page has no username or password field to fill.
    #[error("no {0} field on the page")]
    FieldNotFound(&'static str),
    /// The form was submitted and is still showing, or the success condition
    /// was not met.
    #[error("the site did not accept the login")]
    CredentialsRejected,
    /// Submitting led to a browser error page.
    #[error("the site could not be reached")]
    SiteUnreachable,
    /// The idempotency ledger could not be reached, so nothing was typed: a
    /// fill that cannot be recorded is not started.
    #[error("the idempotency ledger is unavailable")]
    LedgerUnavailable,
    /// The form was filled but its outcome could not be told.
    #[error("sign-in incomplete: {0}")]
    Incomplete(String),
}

impl FillFailure {
    /// The reason the service records. The wire reason is a closed set
    /// shared with every processor, so an origin refusal travels as
    /// [`UseFailureReason::FillIncomplete`]: nothing was filled.
    pub const fn reason(&self) -> UseFailureReason {
        match self {
            Self::SecretUnavailable => UseFailureReason::SecretUnavailable,
            Self::CredentialsRejected => UseFailureReason::CredentialsRejected,
            Self::SiteUnreachable => UseFailureReason::SiteUnreachable,
            Self::InvalidRequest(_)
            | Self::UnknownSession
            | Self::BrowserUnavailable(_)
            | Self::OriginMismatch { .. }
            | Self::FieldNotFound(_)
            | Self::LedgerUnavailable
            | Self::Incomplete(_) => UseFailureReason::FillIncomplete,
        }
    }

    /// Whether the outcome is the final word for its idempotency key. The
    /// outcomes after the form was submitted are: asking again must not type
    /// again. A refusal before anything was typed may succeed when asked
    /// again, so it is not recorded.
    pub const fn is_final(&self) -> bool {
        matches!(
            self,
            Self::CredentialsRejected | Self::SiteUnreachable | Self::Incomplete(_)
        )
    }

    /// The failure as it must be recorded once something was typed: a refusal
    /// that would have been retryable before typing is no longer, because a
    /// retry would type again. The text carries only what [`FillFailure`]
    /// already allows in a log.
    #[must_use]
    pub fn after_typing(self) -> Self {
        if self.is_final() {
            self
        } else {
            Self::Incomplete(self.to_string())
        }
    }
}
