//! Checking, and re-checking, that a caller still holds the authority their
//! call was admitted under.
//!
//! A scoped caller is admitted against a view of the world captured at the
//! moment the call was let through. Anything the call then does has to be
//! checked against the authority as it stands, because the runtime can be
//! replaced, the server can be reconnected and the caller's grant can be
//! withdrawn while the call is still in flight.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::access_policy::{self, Decision, Target};
use crate::contract::PrecommitGuard;
pub use crate::live_access::{AccessError, authorize_live_access, resolve_live_authority};
use crate::runtime::{Access, ResolvedLiveView};

/// Checks a refreshed server against the original catalog authority.
///
/// # Errors
/// Returns [`AccessError::AuthorityChanged`] for a replaced server identity.
pub fn authorize_owned_server(
    access: Access<'_>,
    runtime_generation: u64,
    server: &crate::server_runtime::server::McpServer,
) -> Result<(), AccessError> {
    if server.authority.retiring().load(std::sync::atomic::Ordering::Acquire) {
        return Err(AccessError::AuthorityChanged);
    }
    match access {
        Access::Unrestricted => Ok(()),
        Access::Disabled => Err(AccessError::Denied),
        Access::Scoped(scope) => {
            let identity = scope
                .captured
                .servers
                .iter()
                .find(|identity| identity.name == server.config.name)
                .ok_or(AccessError::AuthorityChanged)?;
            if scope.captured.runtime_generation != runtime_generation
                || identity.authority_id != server.authority.id()
                || identity.source != server.config.source
                || identity.scope != server.config.scope
                || identity.connection_generation != server.connection_generation
                || identity.catalog_generation != server.catalog_generation
                || identity.auth_generation != server.auth_generation
            {
                return Err(AccessError::AuthorityChanged);
            }
            Ok(())
        }
    }
}

/// Holds one current live-authority snapshot for the length of an MCP
/// operation.
///
/// The snapshot is taken before any catalog or connection lock is acquired and
/// can be retaken after a preliminary effect, so a call that has already
/// changed something can still be refused before it reports success.
#[derive(Debug)]
pub struct OperationAccessGuard<'access> {
    access: Access<'access>,
    runtime_generation: u64,
    live_view: Option<ResolvedLiveView>,
}

impl<'access> OperationAccessGuard<'access> {
    /// Takes the first snapshot.
    ///
    /// # Errors
    ///
    /// Returns whatever [`resolve_live_authority`] failed with.
    pub async fn new(access: Access<'access>, runtime_generation: u64) -> Result<Self, AccessError> {
        let mut guard = Self {
            access,
            runtime_generation,
            live_view: None,
        };
        guard.refresh().await?;
        Ok(guard)
    }

    /// Verifies the currently owned server after a catalog refresh.
    ///
    /// # Errors
    /// Returns [`AccessError::AuthorityChanged`] for a replaced server identity.
    pub fn authorize_owned_server(&self, server: &crate::server_runtime::server::McpServer) -> Result<(), AccessError> {
        authorize_owned_server(self.access, self.runtime_generation, server)
    }

    /// Retakes the snapshot, discarding the one it held.
    ///
    /// # Errors
    ///
    /// Returns whatever [`resolve_live_authority`] failed with.
    pub async fn refresh(&mut self) -> Result<(), AccessError> {
        self.live_view = None;
        self.live_view = resolve_live_authority(self.access, self.runtime_generation).await?;
        Ok(())
    }

    /// Checks the snapshot it holds still reaches `target`.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError::Denied`] for a caller with no authority and
    /// [`AccessError::AuthorityChanged`] when the snapshot no longer reaches
    /// the target.
    pub fn authorize(&self, target: Target<'_>) -> Result<(), AccessError> {
        match self.access {
            Access::Unrestricted => Ok(()),
            Access::Disabled => Err(AccessError::Denied),
            Access::Scoped(scope) => {
                let live = self.live_view.as_ref().ok_or(AccessError::AuthorityChanged)?;
                if access_policy::authorize(scope.captured, &live.view, target) == Decision::Allow {
                    Ok(())
                } else {
                    Err(AccessError::AuthorityChanged)
                }
            }
        }
    }

    /// Retakes the snapshot and checks the fresh one reaches `target`.
    ///
    /// # Errors
    ///
    /// Returns whatever refreshing or authorizing failed with.
    pub async fn refresh_and_authorize(&mut self, target: Target<'_>) -> Result<(), AccessError> {
        self.refresh().await?;
        self.authorize(target)
    }

    /// Whether the snapshot it holds reaches `target`, with the reason
    /// discarded.
    #[must_use]
    pub fn allows(&self, target: Target<'_>) -> bool {
        self.authorize(target).is_ok()
    }
}

/// Takes a fresh snapshot purely to check `target` is still within reach.
///
/// # Errors
///
/// Returns whatever taking or checking the snapshot failed with.
pub async fn reauthorize_operation(
    access: Access<'_>,
    runtime_generation: u64,
    target: Target<'_>,
) -> Result<(), AccessError> {
    OperationAccessGuard::new(access, runtime_generation)
        .await?
        .authorize(target)
}

/// The guard a transport holds while it commits the bytes of a request against
/// one server.
#[derive(Debug)]
pub struct ServerAccessPrecommit<'access> {
    access: Access<'access>,
    runtime_generation: u64,
    retiring: Option<&'access AtomicBool>,
    target: Target<'access>,
    live_view: Mutex<Option<ResolvedLiveView>>,
}

impl<'access> ServerAccessPrecommit<'access> {
    /// A guard that checks `target` against `access` before each request.
    #[must_use]
    pub const fn new(
        access: Access<'access>,
        runtime_generation: u64,
        target: Target<'access>,
        retiring: Option<&'access AtomicBool>,
    ) -> Self {
        Self {
            access,
            runtime_generation,
            retiring,
            target,
            live_view: Mutex::new(None),
        }
    }

    /// Whether the guard is currently holding a resolved authority.
    #[must_use]
    pub fn holds_authority(&self) -> bool {
        self.live_view
            .lock()
            .expect("the precommit authority lock is never held across a panic")
            .is_some()
    }
}

#[async_trait::async_trait(?Send)]
impl PrecommitGuard for &ServerAccessPrecommit<'_> {
    type Error = AccessError;

    async fn acquire(&self) -> Result<(), AccessError> {
        if self.retiring.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            self.release();
            return Err(AccessError::Cancelled);
        }
        match authorize_live_access(self.access, self.runtime_generation, self.target).await {
            Ok(live) => {
                if self.retiring.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    self.release();
                    return Err(AccessError::Cancelled);
                }
                *self
                    .live_view
                    .lock()
                    .expect("the precommit authority lock is never held across a panic") = live;
                Ok(())
            }
            Err(error) => {
                self.release();
                Err(error)
            }
        }
    }

    fn release(&self) {
        self.live_view
            .lock()
            .expect("the precommit authority lock is never held across a panic")
            .take();
    }
}

#[cfg(test)]
mod tests;
