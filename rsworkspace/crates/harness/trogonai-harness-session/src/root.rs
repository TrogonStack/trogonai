//! The directory every session on this machine is stored under.
//!
//! Opening it is where the private-state rules are enforced: a writer makes the
//! two directories if they are missing and holds them to `0700`, and a reader
//! makes nothing. A reader finding nothing there is not a failure, because
//! somebody who has never run the runtime has no sessions directory and creating one to
//! discover that would write during a read. That is [`SessionsRoot::absent`],
//! which answers every question with the same answer an empty directory would.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::private_state::{FileKind, HostFailureError, LeafName, Mode, Opened, Stat};
use trogonai_harness_host::{PrivateDirHandle, PrivateStore};
use trogonai_harness_types::Profile;

use crate::authority::{AuthorityError, open_session_file};
use crate::discovery::{CandidateError, read_conversation_metadata};
use crate::log::SessionOpenError;
use crate::log_markers::{EVENTS_FILE, OpenMode};
use crate::replay::{ReplayError, read_subagent_child_identity};

/// The sessions directory, open, or known to be absent.
#[derive(Debug, Clone)]
pub struct SessionsRoot {
    sessions: Option<PrivateStore>,
    display_root: PathBuf,
    mode: OpenMode,
}

impl SessionsRoot {
    /// A root that is not there, and will not be made.
    ///
    /// Only a reader gets one. Every method that needs the directory answers
    /// [`SessionOpenError::NotFound`], which is the same thing an empty
    /// directory would say and is what a caller listing sessions wants to hear.
    #[must_use]
    pub fn absent(display_root: impl Into<PathBuf>) -> Self {
        Self {
            sessions: None,
            display_root: display_root.into(),
            mode: OpenMode::ReadOnly,
        }
    }

    /// A root over a directory somebody else already opened and vouched for.
    ///
    /// The sessions directory is normally reached from a home directory, which
    /// is what [`Self::from_home`] does. A recovery is written somewhere else
    /// first and moved into place once it is whole, and that somewhere else is
    /// a sessions directory in every respect except how it was reached, which
    /// is the only reason this exists.
    #[must_use]
    pub fn over(sessions: PrivateStore, display_root: impl Into<PathBuf>, mode: OpenMode) -> Self {
        Self {
            sessions: Some(sessions),
            display_root: display_root.into(),
            mode,
        }
    }

    /// The sessions directory inside an already-open home directory.
    ///
    /// A writer creates `.trogonai-agent` and `sessions` if they are missing, forces both
    /// to `0700`, and syncs each parent so a directory that exists survives a
    /// power cut. A reader creates nothing and answers [`Self::absent`] for
    /// either one being missing.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::PathUnsafe`] when either name leads to something
    /// that is not a plain directory, and
    /// [`SessionOpenError::PermissionsUnsupported`] when the host cannot hold
    /// one to its owner.
    pub async fn from_home(
        home: &dyn PrivateDirHandle,
        home_path: impl AsRef<Path>,
        mode: OpenMode,
    ) -> Result<Self, SessionOpenError> {
        Self::from_profile(home, &Profile::in_home(home_path), mode).await
    }

    /// Opens sessions under a selected profile through its already-open parent.
    ///
    /// # Errors
    /// Returns an error when the selected path or its private storage is unsafe.
    pub async fn from_profile(
        parent: &dyn PrivateDirHandle,
        profile: &Profile,
        mode: OpenMode,
    ) -> Result<Self, SessionOpenError> {
        if !profile.root().is_absolute() && !profile.root().to_str().is_some_and(|root| root.starts_with('/')) {
            return Err(SessionOpenError::PathUnsafe);
        }
        let profile_name = profile
            .root()
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| LeafName::new(*name).is_ok())
            .ok_or(SessionOpenError::PathUnsafe)?;
        let display_root = profile.sessions_dir();
        let home = parent;
        let Some(durable) = child(home, profile_name, mode).await? else {
            return Ok(Self::absent(display_root));
        };
        if matches!(mode, OpenMode::Writable) {
            sync(home).await?;
        }

        let Some(sessions) = child(durable.as_ref(), Profile::SESSIONS_DIR, mode).await? else {
            return Ok(Self::absent(display_root));
        };
        if matches!(mode, OpenMode::Writable) {
            sync(durable.as_ref()).await?;
        }

        Ok(Self {
            sessions: Some(PrivateStore::new(sessions)),
            display_root,
            mode,
        })
    }

    /// The path this root would be spelled as, whether or not it is there.
    ///
    /// It is what a listing prints and what a diagnostic names. It is never
    /// resolved to reach anything: the handle is.
    #[must_use]
    pub fn display_root(&self) -> &Path {
        &self.display_root
    }

    /// Whether this root may be written to.
    #[must_use]
    pub const fn mode(&self) -> OpenMode {
        self.mode
    }

    /// The open directory, if there is one.
    #[must_use]
    pub const fn sessions(&self) -> Option<&PrivateStore> {
        self.sessions.as_ref()
    }

    /// The open directory, or why there is nothing to read.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when the root is [`Self::absent`].
    pub fn require(&self) -> Result<&PrivateStore, SessionOpenError> {
        self.sessions.as_ref().ok_or(SessionOpenError::NotFound)
    }

    /// The open directory, or why nothing may be written to it.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when the root is [`Self::absent`] or was opened
    /// read-only.
    pub fn require_writable(&self) -> Result<&PrivateStore, SessionOpenError> {
        match self.mode {
            OpenMode::Writable => self.require(),
            OpenMode::ReadOnly => Err(SessionOpenError::NotFound),
        }
    }

    /// Whether the log opens as a subagent child branch.
    ///
    /// A conversation-format session answers from its metadata record. An event
    /// log answers from the immutable first frame, which is how older sessions
    /// kept the bit before metadata existed.
    ///
    /// # Errors
    ///
    /// [`SessionOpenError::NotFound`] when there is no such session, and
    /// [`SubagentChildIdentityError`] when what is stored is not readable.
    pub async fn load_subagent_child_identity(
        &self,
        session_id: &trogonai_harness_types::SessionId,
    ) -> Result<bool, SubagentChildIdentityError> {
        let sessions = self.require().map_err(|_| SubagentChildIdentityError::NotFound)?;
        let dir = crate::log::open_session_dir(sessions.handle().as_ref(), session_id, OpenMode::ReadOnly)
            .await
            .map_err(SubagentChildIdentityError::from)?;
        let store = PrivateStore::new(dir);
        if let Some(metadata) = read_conversation_metadata(&store).await? {
            if &metadata.id != session_id {
                return Err(SubagentChildIdentityError::InvalidMetadata);
            }
            return Ok(metadata.subagent_child);
        }
        let Some(file) = open_session_file(store.handle().as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
            .await
            .map_err(SubagentChildIdentityError::from)?
        else {
            return Err(SubagentChildIdentityError::NotFound);
        };
        let size = file.stat().await.map_err(SubagentChildIdentityError::from)?.size;
        let bytes = file
            .read_all(usize::try_from(size).map_err(|_| SubagentChildIdentityError::InvalidFormat)?)
            .await
            .map_err(SubagentChildIdentityError::from)?;
        let text = String::from_utf8(bytes).map_err(|_| SubagentChildIdentityError::InvalidFormat)?;
        read_subagent_child_identity(&text).map_err(SubagentChildIdentityError::from)
    }
}

/// Why a session's child-privacy bit could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SubagentChildIdentityError {
    /// There is no such session.
    #[error("there is no such session")]
    NotFound,
    /// The metadata names another session.
    #[error("the metadata names another session")]
    InvalidMetadata,
    /// What is stored is not a session this runtime reads.
    #[error("what is stored is not a session this trogonai reads")]
    InvalidFormat,
    /// The host refused the read.
    #[error(transparent)]
    Open(#[from] SessionOpenError),
}

impl From<ReplayError> for SubagentChildIdentityError {
    fn from(_: ReplayError) -> Self {
        Self::InvalidFormat
    }
}

impl From<CandidateError> for SubagentChildIdentityError {
    fn from(error: CandidateError) -> Self {
        match error {
            CandidateError::Authority(error) => error.into(),
            CandidateError::UnsupportedSchema | CandidateError::LegacyTooLarge => Self::InvalidFormat,
        }
    }
}

impl From<AuthorityError> for SubagentChildIdentityError {
    fn from(error: AuthorityError) -> Self {
        match error {
            AuthorityError::NotFound => Self::NotFound,
            AuthorityError::Malformed => Self::InvalidFormat,
            _ => Self::Open(SessionOpenError::NotFound),
        }
    }
}

impl From<trogonai_harness_host::HostFailureError> for SubagentChildIdentityError {
    fn from(failure: trogonai_harness_host::HostFailureError) -> Self {
        Self::Open(opening(failure))
    }
}

/// Opens one directory under another, making it when a writer needs it.
///
/// `None` is a reader finding nothing, which is an answer rather than a
/// failure.
async fn child(
    parent: &dyn PrivateDirHandle,
    name: &str,
    mode: OpenMode,
) -> Result<Option<Arc<dyn PrivateDirHandle>>, SessionOpenError> {
    let leaf = LeafName::new(name).map_err(|_| SessionOpenError::PathUnsafe)?;
    let dir = match mode {
        OpenMode::ReadOnly => match parent.open_child_dir(&leaf).await {
            Ok(Some(dir)) => dir,
            Ok(None) => return Ok(None),
            Err(failure) => return Err(opening(failure)),
        },
        OpenMode::Writable => match parent.open_or_create_child_dir(&leaf, Mode::PRIVATE_DIR).await {
            Ok(Opened::Existing(dir) | Opened::Created(dir)) => dir,
            Err(failure) => return Err(opening(failure)),
        },
    };

    if matches!(mode, OpenMode::Writable) {
        dir.set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| SessionOpenError::PermissionsUnsupported)?;
    }
    verify(dir.stat().await.map_err(opening)?, mode)?;
    Ok(Some(dir))
}

/// Holds a directory to being a directory, and to being its owner's alone.
///
/// A reader is refused a directory anyone may write to, because what the runtime would
/// read out of one is not necessarily the runtime's. It is not refused a directory that
/// is merely readable by others: that is somebody's own choice about their own
/// files, and refusing to read them would be the runtime overruling it.
fn verify(stat: Stat, mode: OpenMode) -> Result<(), SessionOpenError> {
    if !matches!(stat.kind, FileKind::Directory) {
        return Err(SessionOpenError::PathUnsafe);
    }
    match mode {
        OpenMode::Writable if !stat.is_private_dir() => Err(SessionOpenError::PermissionsUnsupported),
        OpenMode::ReadOnly if stat.mode.is_writable_by_group_or_other() => {
            Err(SessionOpenError::PermissionsUnsupported)
        }
        _ => Ok(()),
    }
}

/// Flushes the names in a directory, so one just made is still there later.
async fn sync(dir: &dyn PrivateDirHandle) -> Result<(), SessionOpenError> {
    dir.sync().await.map_err(opening)
}

/// A name that leads out of the directory is the path being unsafe rather than
/// the host being unable.
fn opening(failure: HostFailureError) -> SessionOpenError {
    match failure {
        HostFailureError::Symlink | HostFailureError::WrongKind => SessionOpenError::PathUnsafe,
        other => SessionOpenError::Host(other),
    }
}

#[cfg(test)]
#[path = "root_tests.rs"]
mod tests;
