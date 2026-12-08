//! The notes the runtime leaves itself about sessions whose usage was never counted.
//!
//! A session that spent tokens and then died before its usage reached the
//! profile ledger owes something nobody can see. A marker in the profile names
//! that session and the moment its state was last known good, so a later runtime can
//! come back, replay it, and settle what is owed.
//!
//! Markers are only ever cleared once the settled checkpoint is on storage, so
//! a marker that is still there is always the truth: either the work is
//! outstanding, or the confirmation that it is not never landed. Both are
//! answered the same way, by doing it again.
//!
//! Everything in the directory is a marker. A name in it that is not a session
//! id, an entry that is not a file, a file that does not read back as a marker,
//! or more of them than the runtime ever writes, all mean the directory is not the runtime's, and
//! the whole index is refused rather than partly believed.

use crate::profile::constants::MARKER_PREFIX;
pub use crate::profile::constants::{MAX_USAGE_RECOVERY_MARKER_BYTES, MAX_USAGE_RECOVERY_SESSIONS};
use crate::session::usage::{Snapshot, needs_profile_recovery};
use trogonai_harness_host::private_state::{PrivateStore, Stat};
use trogonai_harness_host::{Clock, DurableError, HostFailureError, LeafName};
use trogonai_harness_types::profile::Profile;
use trogonai_harness_types::{SessionId, UnixMillis};

/// What a session last wrote down about itself, as far as its usage goes.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionUsageState {
    /// When the session was last written.
    pub updated_at: UnixMillis,
    /// What it had spent, or `None` for a session written before the runtime kept count.
    pub usage: Option<Snapshot>,
}

/// Why the recovery index could not be believed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageRecoveryIndexError {
    /// Something in the directory is not what the runtime writes there.
    #[error("the usage recovery index holds something trogonai did not write")]
    Invalid,
    /// The host could not restrict the directory to its owner.
    #[error("this host cannot restrict the recovery index to its owner")]
    PermissionsUnsupported,
    /// There is no profile directory to hold an index.
    #[error("this machine has no trogonai profile to record recovery in")]
    ProfileMissing,
    /// The host refused the work.
    #[error("the usage recovery index could not be read or written: {0}")]
    Host(HostFailureError),
}

impl From<HostFailureError> for UsageRecoveryIndexError {
    fn from(failure: HostFailureError) -> Self {
        match failure {
            HostFailureError::Symlink | HostFailureError::WrongKind => Self::Invalid,
            other => Self::Host(other),
        }
    }
}

impl From<DurableError> for UsageRecoveryIndexError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::PathUnsafe => Self::Invalid,
            DurableError::PermissionsUnsupported => Self::PermissionsUnsupported,
            DurableError::AccessDenied => Self::Host(HostFailureError::PermissionDenied),
            DurableError::NotWritten(failure) | DurableError::Indeterminate(failure) | DurableError::Host(failure) => {
                failure.into()
            }
        }
    }
}

/// Whether a marker already standing for this session is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkDemand {
    /// Write only if this session is not already marked.
    OnlyIfUnmarked,
    /// Write over whatever is there, unless it already says the same thing.
    Replace,
}

/// What a checkpoint has to carry so the marker can be settled afterwards.
///
/// The timestamp is written into the session checkpoint itself, which is what
/// makes the marker and the checkpoint name the same moment. Nothing else can
/// pair them: the marker is in the profile and the checkpoint is in the session,
/// and no host writes both at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageRecoveryCheckpoint {
    /// Whether this session still owes the profile ledger something.
    pub recovery_pending: bool,
    /// The moment the checkpoint is being written as.
    pub timestamp: UnixMillis,
}

/// One session the index says still owes usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageRecoverySession {
    /// The session that owes it.
    pub id: SessionId,
    /// The moment its state was last known settled.
    pub protected_updated_at: UnixMillis,
}

/// What a marker file says.
///
/// Only the timestamp, but held as a value because the spelling on disk is a
/// wire format two versions of the runtime have to agree on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageRecoveryMarker {
    /// The moment the session's state was last known settled.
    pub protected_updated_at: UnixMillis,
}

impl UsageRecoveryMarker {
    /// Reads a marker file back.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::Invalid`] for anything the runtime would not have
    /// written: a missing prefix, a missing newline, no timestamp between them,
    /// a timestamp that is not a number, or one from before the epoch.
    pub fn parse(bytes: &[u8]) -> Result<Self, UsageRecoveryIndexError> {
        let refused = || UsageRecoveryIndexError::Invalid;
        let text = std::str::from_utf8(bytes).map_err(|_| refused())?;
        let body = text
            .strip_prefix(MARKER_PREFIX)
            .and_then(|rest| rest.strip_suffix('\n'))
            .ok_or_else(refused)?;
        if body.is_empty() {
            return Err(refused());
        }
        let millis: i64 = body.parse().map_err(|_| refused())?;
        if millis < 0 {
            return Err(refused());
        }
        Ok(Self {
            protected_updated_at: UnixMillis::new(millis),
        })
    }

    /// The marker as it is written.
    #[must_use]
    pub fn encode(&self) -> String {
        format!("{MARKER_PREFIX}{}\n", self.protected_updated_at.as_millis())
    }
}

/// The directory of markers, once it has been confirmed to be the runtime's own.
#[derive(Debug, Clone)]
pub struct UsageRecoveryIndex {
    dir: PrivateStore,
}

impl UsageRecoveryIndex {
    /// Opens the index if it is already there, creating nothing.
    ///
    /// `None` means no session has ever been marked, which is not an error and
    /// must not become a written directory: asking a question should not leave
    /// a trace.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::Invalid`] when the profile or the index is
    /// not a directory only its owner can enter.
    pub async fn open(home: &PrivateStore) -> Result<Option<Self>, UsageRecoveryIndexError> {
        let Some(profile) = open_private_child(home, &home.profile_directory()).await? else {
            return Ok(None);
        };
        let Some(dir) = open_private_child(&profile, &recovery_name()).await? else {
            return Ok(None);
        };
        Ok(Some(Self { dir }))
    }

    /// Opens the index, bringing it into being if it is not there yet.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::ProfileMissing`] when there is no profile
    /// yet, which is not something this can fix: the profile is where the
    /// ledger the markers are settled against lives, so a machine without one
    /// has nowhere to record what it owes.
    pub async fn open_or_create(home: &PrivateStore) -> Result<Self, UsageRecoveryIndexError> {
        let Some(profile) = open_private_child(home, &home.profile_directory()).await? else {
            return Err(UsageRecoveryIndexError::ProfileMissing);
        };
        Ok(Self {
            dir: profile.child(&recovery_name()).await?,
        })
    }

    /// What the index says about one session, if it says anything.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::Invalid`] when a file is there under that
    /// name but is not a marker the runtime wrote.
    pub async fn marker(&self, session: &SessionId) -> Result<Option<UsageRecoveryMarker>, UsageRecoveryIndexError> {
        let name = session_name(session)?;
        let Some(file) = self.dir.handle().open_child_file(&name).await? else {
            return Ok(None);
        };
        let stat = file.stat().await?;
        confirm_marker_file(stat)?;
        let bytes = file
            .read_all(MAX_USAGE_RECOVERY_MARKER_BYTES)
            .await
            .map_err(|_| UsageRecoveryIndexError::Invalid)?;
        UsageRecoveryMarker::parse(&bytes).map(Some)
    }

    /// Records that a session owes usage nobody has counted.
    ///
    /// Writing the same timestamp that is already there is not a write: the
    /// marker already says it.
    ///
    /// # Errors
    ///
    /// The refusals of [`UsageRecoveryIndex::marker`], and whatever the host
    /// says about the write.
    pub async fn mark(
        &self,
        session: &SessionId,
        protected_updated_at: UnixMillis,
        demand: MarkDemand,
    ) -> Result<(), UsageRecoveryIndexError> {
        if protected_updated_at.as_millis() < 0 {
            return Err(UsageRecoveryIndexError::Invalid);
        }
        let standing = self.marker(session).await?;
        match (demand, standing) {
            (MarkDemand::OnlyIfUnmarked, Some(_)) => return Ok(()),
            (_, Some(marker)) if marker.protected_updated_at == protected_updated_at => {
                return Ok(());
            }
            _ => {}
        }
        let written = UsageRecoveryMarker { protected_updated_at };
        self.dir
            .replace(&session_name(session)?, written.encode().as_bytes())
            .await?;
        Ok(())
    }

    /// Takes a session's marker away, once what it stood for is settled.
    ///
    /// A session with no marker is already clear, so clearing it again is not
    /// an error and does not touch the directory.
    ///
    /// # Errors
    ///
    /// The refusals of [`UsageRecoveryIndex::marker`], and whatever the host
    /// says about the removal.
    pub async fn clear(&self, session: &SessionId) -> Result<(), UsageRecoveryIndexError> {
        let name = session_name(session)?;
        if self.marker(session).await?.is_none() {
            return Ok(());
        }
        match self.dir.handle().remove_child(&name).await {
            Ok(()) | Err(HostFailureError::NotFound) => {}
            Err(failure) => return Err(failure.into()),
        }
        self.dir.handle().sync().await?;
        Ok(())
    }

    /// Marks what a session owes, before the checkpoint that will settle it.
    ///
    /// The marker goes down first and on purpose: a crash between the marker
    /// and the checkpoint leaves a session marked that owes nothing, which the
    /// next run discovers and clears. The other order would leave a session
    /// that owes something with nothing saying so, and nobody would ever look.
    ///
    /// A session that was already owing keeps the moment it was already marked
    /// with, because that older moment is the one the outstanding work has to
    /// be replayed from.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::Invalid`] when the session was last written
    /// at a moment there is no moment after, and whatever the host says about
    /// the write.
    pub async fn prepare_checkpoint(
        &self,
        session: &SessionId,
        state: &SessionUsageState,
        snapshot: &Snapshot,
        clock: &dyn Clock,
    ) -> Result<UsageRecoveryCheckpoint, UsageRecoveryIndexError> {
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let timestamp = if now.as_millis() > state.updated_at.as_millis() {
            now
        } else {
            state
                .updated_at
                .as_millis()
                .checked_add(1)
                .map(UnixMillis::new)
                .ok_or(UsageRecoveryIndexError::Invalid)?
        };
        let recovery_pending = needs_profile_recovery(snapshot);
        if recovery_pending {
            let already_owing = state.usage.as_ref().is_some_and(needs_profile_recovery);
            let (protected_updated_at, demand) = if already_owing {
                (state.updated_at, MarkDemand::OnlyIfUnmarked)
            } else {
                (timestamp, MarkDemand::Replace)
            };
            self.mark(session, protected_updated_at, demand).await?;
        }
        Ok(UsageRecoveryCheckpoint {
            recovery_pending,
            timestamp,
        })
    }

    /// Settles the marker once the checkpoint it was written for is on storage.
    ///
    /// A checkpoint that still owes something leaves its marker standing: the
    /// work is outstanding and the next run has to find it.
    ///
    /// # Errors
    ///
    /// The refusals of [`UsageRecoveryIndex::clear`].
    pub async fn finish_checkpoint(
        &self,
        session: &SessionId,
        checkpoint: UsageRecoveryCheckpoint,
    ) -> Result<(), UsageRecoveryIndexError> {
        if checkpoint.recovery_pending {
            return Ok(());
        }
        self.clear(session).await
    }

    /// Every session the index says still owes usage, by id.
    ///
    /// # Errors
    ///
    /// [`UsageRecoveryIndexError::Invalid`] when anything in the directory is
    /// not a marker: the index is refused whole rather than in part, because a
    /// listing that quietly skips what it could not read would look exactly
    /// like a machine with nothing outstanding.
    pub async fn list(&self) -> Result<Vec<UsageRecoverySession>, UsageRecoveryIndexError> {
        let names = self.dir.handle().children().await?;
        if names.len() > MAX_USAGE_RECOVERY_SESSIONS {
            return Err(UsageRecoveryIndexError::Invalid);
        }
        let mut marked = Vec::with_capacity(names.len());
        for name in names {
            let id = SessionId::new(name.as_str()).map_err(|_| UsageRecoveryIndexError::Invalid)?;
            let marker = self.marker(&id).await?.ok_or(UsageRecoveryIndexError::Invalid)?;
            marked.push(UsageRecoverySession {
                id,
                protected_updated_at: marker.protected_updated_at,
            });
        }
        marked.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
        Ok(marked)
    }
}

/// Opens a child directory only if it is one nobody else can enter.
async fn open_private_child(
    parent: &PrivateStore,
    name: &LeafName,
) -> Result<Option<PrivateStore>, UsageRecoveryIndexError> {
    let opened = match parent.handle().open_child_dir(name).await {
        Ok(Some(dir)) => dir,
        Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
        Err(failure) => return Err(failure.into()),
    };
    if !opened.stat().await?.is_private_dir() {
        return Err(UsageRecoveryIndexError::Invalid);
    }
    Ok(Some(PrivateStore::new(opened)))
}

/// Refuses anything that is not a marker-sized private file.
fn confirm_marker_file(stat: Stat) -> Result<(), UsageRecoveryIndexError> {
    let sized = stat.size != 0 && stat.size <= MAX_USAGE_RECOVERY_MARKER_BYTES as u64;
    if !stat.is_private_file() || !sized {
        return Err(UsageRecoveryIndexError::Invalid);
    }
    Ok(())
}

/// A session id is a name, but only once the host has agreed it is one.
fn session_name(session: &SessionId) -> Result<LeafName, UsageRecoveryIndexError> {
    LeafName::new(session.as_str()).map_err(|_| UsageRecoveryIndexError::Invalid)
}

/// The profile's name, which the runtime chose, and which is therefore a name.
/// The index's name, which the runtime chose, and which is therefore a name.
fn recovery_name() -> LeafName {
    LeafName::new(Profile::USAGE_RECOVERY_DIR).expect("a name trogonai chose itself is a leaf name")
}

#[cfg(test)]
mod tests;
