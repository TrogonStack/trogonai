//! Reading a session somebody else may be writing.
//!
//! A reader may not hold the writer lock, so what it takes instead is the commit
//! lock, and only for as long as it takes to read. Everything the reader will go
//! on to need is copied out while that lock is held: the position, the log
//! through it, and what the session had spent. Once the lock is let go, the
//! boundary is a value nobody else can move.

use std::sync::Arc;

use trogonai_harness_host::private_state::LockError;
use trogonai_harness_host::{Clock, PrivateStore, Timer, cancel::CancelToken};
use trogonai_harness_types::SessionId;

use crate::durable_state::DurableSessionState;
use crate::log::{
    LockKind, MarkerError, Options, SessionLockError, SessionOpenError, commit_lock_name, load_authority,
    load_current_position, load_watermark_position, marker_open_failure, open_managed_file, open_session_dir,
    read_log_through, require_intent_absent,
};
use crate::log_markers::{AUTHORITY_INTENT_FILE, EVENTS_FILE, OpenMode, PUBLICATION_INTENT_FILE};
use crate::replay::{CommitPosition, read_first_generation, replay_boundary, scan_commit_position};
use crate::root::SessionsRoot;

/// A session held still for long enough to be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBoundary {
    session_id: SessionId,
    position: CommitPosition,
    log: String,
}

impl ReadBoundary {
    /// The session this was taken from.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.session_id
    }

    /// Where the log stood.
    #[must_use]
    pub const fn position(&self) -> CommitPosition {
        self.position
    }

    /// The log, through exactly that position and no further.
    #[must_use]
    pub fn log(&self) -> &str {
        &self.log
    }
}

/// Why a session could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadBoundaryError {
    /// The session's directory would not open.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
    /// Something written beside the log would not read, or does not describe it.
    #[error(transparent)]
    Marker(#[from] MarkerError),
    /// The commit lock could not be taken, and not because a run is mid-commit.
    #[error(transparent)]
    Lock(#[from] SessionLockError),
}

impl ReadBoundaryError {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Open(open) => open.name(),
            Self::Marker(marker) => marker.name(),
            Self::Lock(lock) => lock.name(),
        }
    }
}

impl SessionsRoot {
    /// Says a commit is in the way, unless the intent says which commit.
    async fn commit_boundary_unavailable(
        dir: &dyn trogonai_harness_host::PrivateDirHandle,
    ) -> Result<ReadBoundary, ReadBoundaryError> {
        require_intent_absent(dir, AUTHORITY_INTENT_FILE).await?;
        Err(MarkerError::CommitBoundaryUnavailable.into())
    }

    /// Takes a copy of where a session stands, under the commit lock.
    ///
    /// The intent files are checked three times, which is not a mistake: before
    /// the lock, so a caller that would only wait for a run mid-commit does not
    /// wait at all; after taking it, because a commit may have started and
    /// stopped during the wait; and after failing to take it, so the caller
    /// learns which of the two it was.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when there is no such session,
    /// [`MarkerError::CommitBoundaryUnavailable`] when a commit is half-published
    /// or the commit lock is held, and [`MarkerError::InvalidFormat`] when the
    /// watermark does not describe the log beside it.
    pub async fn capture_read_boundary(
        &self,
        session_id: &SessionId,
        options: &Options,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<ReadBoundary, ReadBoundaryError> {
        self.capture_read_boundary_bounded(session_id, options, clock, timer, cancel, usize::MAX)
            .await
    }

    pub(crate) async fn capture_read_boundary_bounded(
        &self,
        session_id: &SessionId,
        options: &Options,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
        max_bytes: usize,
    ) -> Result<ReadBoundary, ReadBoundaryError> {
        let sessions = self.require()?;
        let dir = open_session_dir(sessions.handle().as_ref(), session_id, OpenMode::ReadOnly).await?;
        let store = PrivateStore::new(Arc::clone(&dir));

        require_intent_absent(dir.as_ref(), AUTHORITY_INTENT_FILE).await?;
        options.crash_points.locking(LockKind::Commit);
        let taken = store
            .lock_existing(&commit_lock_name(), options.commit_lock_deadline, clock, timer, cancel)
            .await;
        let _lock = match taken {
            Ok(Some(lock)) => lock,
            Ok(None) => return Self::commit_boundary_unavailable(dir.as_ref()).await,
            Err(LockError::Busy | LockError::Unsupported) => {
                return Self::commit_boundary_unavailable(dir.as_ref()).await;
            }
            Err(error) => return Err(SessionLockError::from(error).into()),
        };
        require_intent_absent(dir.as_ref(), AUTHORITY_INTENT_FILE).await?;
        load_authority(dir.as_ref(), session_id).await?;
        require_intent_absent(dir.as_ref(), PUBLICATION_INTENT_FILE).await?;

        let position = if max_bytes == usize::MAX {
            load_current_position(dir.as_ref(), session_id).await?
        } else {
            let file = open_managed_file(dir.as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
                .await
                .map_err(marker_open_failure)?;
            let head = file
                .read_range(0, max_bytes.min(16 * 1024))
                .await
                .map_err(MarkerError::Host)?;
            let end = head
                .iter()
                .position(|byte| *byte == b'\n')
                .ok_or(MarkerError::InvalidFormat)?;
            let head = std::str::from_utf8(&head[..=end]).map_err(|_| MarkerError::InvalidFormat)?;
            let generation = read_first_generation(head).map_err(MarkerError::from)?;
            load_watermark_position(dir.as_ref(), session_id, generation).await?
        };
        if position.through_event_log_bytes.get() > u64::try_from(max_bytes).unwrap_or(u64::MAX) {
            return Err(MarkerError::InvalidFormat.into());
        }
        let log = read_log_through(dir.as_ref(), position.through_event_log_bytes).await?;
        if max_bytes != usize::MAX {
            scan_commit_position(&log, position).map_err(MarkerError::from)?;
        }

        Ok(ReadBoundary {
            session_id: session_id.clone(),
            position,
            log,
        })
    }

    /// The session as it stands, read without taking it from anybody.
    ///
    /// # Errors
    ///
    /// Whatever [`Self::capture_read_boundary`] refuses, and
    /// [`MarkerError::InvalidFormat`] when the log does not end the boundary its
    /// watermark names.
    pub async fn load_read_only(
        &self,
        session_id: &SessionId,
        options: &Options,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<DurableSessionState, ReadBoundaryError> {
        let boundary = self
            .capture_read_boundary(session_id, options, clock, timer, cancel)
            .await?;
        Ok(replay_boundary(boundary.log(), boundary.position()).map_err(MarkerError::from)?)
    }
}
