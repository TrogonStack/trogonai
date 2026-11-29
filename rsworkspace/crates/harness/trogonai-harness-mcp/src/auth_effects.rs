//! What a caller is allowed to do to a server's credentials, and what to do
//! when the server refuses a call.
//!
//! Authenticating a server changes something every caller shares: the
//! credentials sit on the server record, and once they are refreshed the next
//! caller uses them without asking. So an unrestricted caller may refresh them,
//! and a caller acting under somebody else's narrower grant may not, however
//! plainly the server said it wanted them.
//!
//! When a server does refuse, what happens next is decided from three things
//! and nothing else: whether the runtime may authenticate without a person present,
//! whether retrying the call is safe to do twice, and how many times this call
//! has already gone round.

use trogonai_harness_host::Environment;

use crate::access_policy::Target;
use crate::credentials::MAX_SCOPE_REAUTHORIZATIONS;
use crate::live_access::{AccessError, authorize_live_access};
use crate::runtime::{Access, ResolvedLiveView};

mod constants;
use constants::AUTOMATE_VARIABLE;

/// Whether the call that was refused may simply be made again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AuthRetryPolicy {
    /// Making the call twice is harmless, so it may be retried.
    #[default]
    Safe,
    /// The call is not safe to make twice.
    Never,
}

/// What a caller may do to credentials the whole runtime shares.
#[derive(Clone, Copy, Debug)]
pub struct AuthEffectAccess<'access> {
    /// The authority the call was admitted under.
    pub access: Access<'access>,
    /// Which generation of the runtime admitted it.
    pub runtime_generation: u64,
    /// What the call is reaching for.
    pub target: Target<'access>,
}

impl AuthEffectAccess<'_> {
    /// Checks the authority still reaches the target.
    ///
    /// What it is after is the checking, not the view, so nothing is handed back here either.
    ///
    /// # Errors
    ///
    /// Returns whatever [`authorize_live_access`] failed with.
    pub async fn authorize(&self) -> Result<(), AccessError> {
        let _live: Option<ResolvedLiveView> =
            authorize_live_access(self.access, self.runtime_generation, self.target).await?;
        Ok(())
    }

    /// Whether this caller may change something every other caller shares.
    ///
    /// Only a caller with the whole runtime's authority may: a narrower grant
    /// is authority over what this call does, not over what the next one will
    /// find.
    #[must_use]
    pub const fn permits_shared_effects(&self) -> bool {
        matches!(self.access, Access::Unrestricted)
    }
}

/// What to do about a server that refused a call for want of credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthRejectionAction {
    /// Nothing can be done without a person; say so.
    RequireInteractive,
    /// Get credentials and make the call again.
    AuthorizeAndRetry,
    /// Get credentials, but leave the call alone.
    AuthorizeWithoutRetry,
    /// This call has already been round enough times.
    RetryLimit,
}

/// What a refusal leads to.
///
/// Credentials are still obtained when the call itself cannot be retried,
/// because the next call will want them and getting them now is what makes it
/// work.
#[must_use]
pub const fn auth_rejection_action(
    automated: bool,
    retry_policy: AuthRetryPolicy,
    authorization_attempts: u8,
) -> AuthRejectionAction {
    if !automated {
        return AuthRejectionAction::RequireInteractive;
    }
    if matches!(retry_policy, AuthRetryPolicy::Never) {
        return AuthRejectionAction::AuthorizeWithoutRetry;
    }
    if authorization_attempts >= MAX_SCOPE_REAUTHORIZATIONS {
        return AuthRejectionAction::RetryLimit;
    }
    AuthRejectionAction::AuthorizeAndRetry
}

/// Whether the runtime may complete an authorization with nobody watching.
///
/// Authorizing without a person present means the runtime follows a redirect and posts a
/// form on its own, which is only ever wanted for driving the runtime's own tests. Two
/// things have to hold at once: the variable has to be set, and the server has
/// to be one on this machine. The endpoint check is the one that matters,
/// because it means a variable left set in a shell cannot make the runtime hand
/// credentials to a server on the internet.
#[must_use]
pub fn automated_authorization_enabled(endpoint: &str, environment: &dyn Environment) -> bool {
    if !crate::auth::is_loopback_endpoint(endpoint) {
        return false;
    }
    environment
        .var(AUTOMATE_VARIABLE)
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

#[cfg(test)]
mod tests;
