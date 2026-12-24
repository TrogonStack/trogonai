//! Reading a caller's authority as it stands right now.

use crate::access_policy::{self, Decision, Target};
use crate::runtime::{Access, ResolvedLiveView, RuntimeError};

/// What checking a caller's authority concluded, when it did not allow the call.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    /// The caller holds no MCP authority at all.
    #[error("McpAccessDenied")]
    Denied,
    /// The authority the call was admitted under is not the authority that
    /// stands now.
    #[error("McpAuthorityChanged")]
    AuthorityChanged,
    /// The runtime is shutting down and will not commit anything more.
    #[error("Cancelled")]
    Cancelled,
    /// The authority could not be read at all.
    #[error("{0}")]
    Unresolved(
        /// What reading it failed with.
        RuntimeError,
    ),
}

/// Reads a caller's authority as it stands right now.
///
/// An unrestricted caller has nothing to resolve, so `None` is the answer
/// rather than an empty view. A disabled caller has no authority to read.
///
/// # Errors
///
/// Returns [`AccessError::AuthorityChanged`] when the generations the call was
/// admitted under no longer match the live ones, [`AccessError::Denied`] for a
/// caller with no authority, and [`AccessError::Unresolved`] when the authority
/// could not be read.
pub async fn resolve_live_authority(
    access: Access<'_>,
    runtime_generation: u64,
) -> Result<Option<ResolvedLiveView>, AccessError> {
    match access {
        Access::Unrestricted => Ok(None),
        Access::Disabled => Err(AccessError::Denied),
        Access::Scoped(scope) => {
            if scope.admission_authority_generation == 0 || scope.captured.runtime_generation != runtime_generation {
                return Err(AccessError::AuthorityChanged);
            }
            let live = scope.live.resolve().await.map_err(AccessError::Unresolved)?;
            if live.authority_generation == 0 || live.authority_generation != scope.admission_authority_generation {
                return Err(AccessError::AuthorityChanged);
            }
            if scope.action_authority_generation != 0
                && (live.action_authority_generation == 0
                    || live.action_authority_generation != scope.action_authority_generation)
            {
                return Err(AccessError::AuthorityChanged);
            }
            Ok(Some(live))
        }
    }
}

/// Reads a caller's authority and checks it still reaches `target`.
///
/// # Errors
///
/// Returns whatever [`resolve_live_authority`] failed with, or
/// [`AccessError::AuthorityChanged`] when the live authority no longer reaches
/// the target.
pub async fn authorize_live_access(
    access: Access<'_>,
    runtime_generation: u64,
    target: Target<'_>,
) -> Result<Option<ResolvedLiveView>, AccessError> {
    let live = resolve_live_authority(access, runtime_generation).await?;
    if let Access::Scoped(scope) = access {
        let Some(view) = live.as_ref() else {
            return Err(AccessError::AuthorityChanged);
        };
        if access_policy::authorize(scope.captured, &view.view, target) != Decision::Allow {
            return Err(AccessError::AuthorityChanged);
        }
    }
    Ok(live)
}
