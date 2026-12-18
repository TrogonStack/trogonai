//! Building a recovered session somewhere else until it is whole.
//!
//! So it is assembled under one name inside the sessions directory and moved
//! into place with a single rename once it stands up to being read back. Only
//! one recovery may use that name at a time, which is what the lock beside it
//! is for, and a recovery that stopped halfway leaves its half behind, which is
//! what the sweep at the start of the next one is for.

use crate::constants::RECOVERY_STAGING_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::{STAGED_SESSION_LOCK, STAGING_DIR, STAGING_LOCK};
use std::time::Duration;

use trogonai_harness_host::private_state::FileKind;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{DurableError, PrivateFileLock, PrivateStore, trace_log};
use trogonai_harness_types::id::SessionId;

use crate::durable_state::DurableSessionState;
use crate::log::{Options, SessionLockError, SessionOpenError, session_leaf};
use crate::log_markers::OpenMode;
use crate::pristine::PristineDiscardDisposition;
use crate::root::SessionsRoot;
use crate::start::{StartError, attach_writable_child_capability};
use crate::store::SessionStore;
use crate::writable::{SessionHost, WritableSession};

/// What became of a staged session that was asked to be moved into place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPromotionStatus {
    /// The session is in the sessions directory and both parents were synced.
    Promoted,
    /// The move happened and nothing can say whether it will outlast a crash.
    Indeterminate,
}

impl RecoveryPromotionStatus {
    /// The word a trace line spells this with.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Promoted => "promoted",
            Self::Indeterminate => "indeterminate",
        }
    }
}

/// Why a recovery could not be staged.
#[derive(Debug, thiserror::Error)]
pub enum RecoveryStagingError {
    /// There is no sessions directory to stage inside of.
    #[error(transparent)]
    Unavailable(#[from] SessionOpenError),
    /// Somebody else is recovering into the same place.
    #[error(transparent)]
    Held(#[from] SessionLockError),
}

impl RecoveryStagingError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Unavailable(error) => error.name(),
            Self::Held(error) => error.name(),
        }
    }
}

impl SessionStore {
    /// Takes the right to be the only recovery staging into this store.
    ///
    /// The lock is held in the sessions directory rather than in the staging
    /// directory, because the staging directory is itself what is being
    /// contended for: it is made by whoever holds this and taken away again by
    /// the same.
    ///
    /// # Errors
    ///
    /// See [`RecoveryStagingError`].
    pub async fn acquire_recovery_staging_lock(
        &self,
        within: Duration,
        host: &SessionHost<'_>,
    ) -> Result<PrivateFileLock, RecoveryStagingError> {
        let sessions = self.root().require()?;
        let name = session_leaf(STAGING_LOCK)?;
        let lock = sessions
            .lock(&name, within, host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(SessionLockError::from)?;
        Ok(lock)
    }
}

/// Why a directory beside the sessions could not be opened or written.
///
/// A private-state failure and a session-directory failure name the same
/// handful of things; this is the one place the recovery staging directory
/// spells the first as the second.
fn open_failure(error: DurableError) -> SessionOpenError {
    match error {
        DurableError::PathUnsafe => SessionOpenError::PathUnsafe,
        DurableError::PermissionsUnsupported | DurableError::AccessDenied => SessionOpenError::PermissionsUnsupported,
        DurableError::NotWritten(failure) | DurableError::Indeterminate(failure) | DurableError::Host(failure) => {
            SessionOpenError::Host(failure)
        }
    }
}

/// The directory a recovery is assembled in, for as long as one is.
///
/// Taking it away is asynchronous, so it cannot be a drop, and is [`Self::close`] instead.
#[must_use = "a staging directory nobody closes is left beside the sessions"]
#[derive(Debug)]
pub struct RecoveryStaging {
    root: SessionsRoot,
    parent: PrivateStore,
}

impl RecoveryStaging {
    /// Makes the staging directory, or opens the one already there.
    ///
    /// One already being there means the last recovery did not finish, not that
    /// another is running: that is what the lock says, and a caller is expected
    /// to be holding it. What the last one left behind is swept by
    /// [`Self::clean_abandoned`].
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when the store has no sessions directory,
    /// and [`SessionOpenError::PathUnsafe`] when something that is not a plain
    /// private directory holds the name.
    pub async fn open(store: &SessionStore) -> Result<Self, SessionOpenError> {
        let sessions = store.root().require()?;
        let name = session_leaf(STAGING_DIR)?;
        let staging = sessions.child(&name).await.map_err(open_failure)?;
        Ok(Self {
            root: SessionsRoot::over(
                staging,
                store.root().display_root().join(STAGING_DIR),
                OpenMode::Writable,
            ),
            parent: sessions.clone(),
        })
    }

    /// The staging directory as a sessions root of its own.
    #[must_use]
    pub const fn root(&self) -> &SessionsRoot {
        &self.root
    }

    /// Brings a recovered session into being inside the staging directory.
    ///
    /// Nothing is kept in step with its commits: the store's latest pointer is
    /// told about a recovery only once the session has been moved into place,
    /// because until then there is nothing at the name it would be pointed at.
    ///
    /// # Errors
    ///
    /// See [`StartError`].
    pub async fn start_session(
        &self,
        initial_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<WritableSession, StartError> {
        let mut session = self
            .root
            .start_writable_session_with_lifecycle(initial_state, options, None, host)
            .await?;
        attach_writable_child_capability(self.root.display_root(), &mut session).await?;
        Ok(session)
    }

    /// Throws away whatever an earlier recovery left staged.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::Host`] when a name could not be looked at or
    /// removed. Nothing has been half-removed on that answer only in the sense
    /// that what is left is what the next sweep will find again.
    pub async fn clean_abandoned(&self, tracer: &Tracer) -> Result<(), SessionOpenError> {
        let staging = self.root.require()?;
        let mut changed = false;
        for name in staging.handle().children().await.map_err(SessionOpenError::Host)? {
            let Some(stat) = staging
                .handle()
                .stat_child(&name)
                .await
                .map_err(SessionOpenError::Host)?
            else {
                continue;
            };
            if stat.kind != FileKind::Directory || SessionId::new(name.as_str()).is_err() {
                continue;
            }
            staging
                .handle()
                .remove_child_tree(&name)
                .await
                .map_err(SessionOpenError::Host)?;
            changed = true;
            trace_log!(tracer, TRACE_SCOPE, "event=recovery_staging_abandoned_target_removed");
        }
        if changed {
            staging.sync().await.map_err(open_failure)?;
        }
        Ok(())
    }

    /// Moves a staged session into the sessions directory it belongs in.
    ///
    /// The rename is what makes the recovery real, and it is one step: either
    /// the whole session is at its name or none of it is. Both directories are
    /// synced afterwards, and a sync that will not answer is the only reason
    /// this says [`RecoveryPromotionStatus::Indeterminate`], because by then the
    /// session is already there and the question is only whether it stays.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::Host`] when the move itself did not happen, which
    /// leaves the session staged and the caller free to throw it away.
    pub async fn promote(
        &self,
        store: &SessionStore,
        session_id: &SessionId,
    ) -> Result<RecoveryPromotionStatus, SessionOpenError> {
        let staging = self.root.require()?;
        let sessions = store.root().require()?;
        let name = session_leaf(session_id.as_str())?;
        staging
            .handle()
            .rename_child_into(&name, sessions.handle().as_ref(), &name)
            .await
            .map_err(SessionOpenError::Host)?;
        if sessions.sync().await.is_err() || staging.sync().await.is_err() {
            return Ok(RecoveryPromotionStatus::Indeterminate);
        }
        Ok(RecoveryPromotionStatus::Promoted)
    }

    /// Throws away a session that was staged and will not be moved into place.
    ///
    /// Takes the session by value for the same reason [a discarded pristine
    /// session][SessionStore::discard_pristine_started_session] is taken by
    /// value. A staged session that is keeping something in step with its
    /// commits is retained rather than removed, because something outside the
    /// staging directory has been told about it.
    pub async fn discard(&self, mut session: WritableSession, tracer: &Tracer) -> PristineDiscardDisposition {
        if !matches!(self.root.mode(), OpenMode::Writable) || session.commit_lifecycle_mut().is_some() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=retained reason=guard_failed"
            );
            return PristineDiscardDisposition::Retained;
        }
        if !session.stands_in(self.root.display_root()) {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=retained reason=store_root_mismatch"
            );
            return PristineDiscardDisposition::Retained;
        }
        let Some(staging) = self.root.sessions() else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=indeterminate stage=sessions_root"
            );
            return PristineDiscardDisposition::Indeterminate;
        };
        let Ok(name) = session_leaf(session.active_id().as_str()) else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=retained reason=store_root_mismatch"
            );
            return PristineDiscardDisposition::Retained;
        };
        if let Err(failure) = staging.handle().remove_child_tree(&name).await {
            let failure = failure.name();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=indeterminate stage=delete err={failure}"
            );
            return PristineDiscardDisposition::Indeterminate;
        }
        if let Err(error) = staging.sync().await {
            let error = error.name();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_discard disposition=indeterminate stage=sync err={error}"
            );
            return PristineDiscardDisposition::Indeterminate;
        }
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event=recovery_staging_discard disposition=discarded"
        );
        PristineDiscardDisposition::Discarded
    }

    /// Takes the staging directory away again.
    ///
    /// Only an empty one goes: anything still staged is somebody's half-written
    /// recovery, and leaving the directory is what lets the next sweep find it.
    /// A name that would not go is not reported, because the next recovery will
    /// open the same directory and carry on. The lock its starts took goes
    /// first: no start is running once the staging directory is being closed.
    pub async fn close(self, tracer: &Tracer) {
        let Ok(name) = session_leaf(STAGING_DIR) else {
            return;
        };
        if let (Some(staging), Ok(starts)) = (self.root.sessions(), session_leaf(STAGED_SESSION_LOCK))
            // A tree removal, because one that is not there is no failure.
            && staging.handle().remove_child_tree(&starts).await.is_err()
        {
            return;
        }
        if self.parent.handle().remove_child(&name).await.is_err() {
            return;
        }
        if let Err(error) = self.parent.sync().await {
            let error = error.name();
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event=recovery_staging_cleanup disposition=indeterminate err={error}"
            );
        }
    }
}

#[cfg(test)]
#[path = "recovery_staging_tests.rs"]
mod tests;
