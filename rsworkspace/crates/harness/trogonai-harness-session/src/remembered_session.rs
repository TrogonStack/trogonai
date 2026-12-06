//! The file that remembers which session a workspace last continued.

pub use crate::constants::CONTINUE_DIR;
pub use crate::constants::MAX_REMEMBERED_BYTES;
use trogonai_harness_host::private_state::{DurableError, LeafName, Mode, PrivateStore};
use trogonai_harness_host::{FileKind, PrivateFileHandle};
use trogonai_harness_types::{ContentHash, SessionId};

use crate::layout::WorkspaceRoot;
use crate::log_markers::OpenMode;
use crate::store::SessionStore;

/// What is stored is not a remembered session selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("what is stored is not a remembered session selection")]
pub struct InvalidRememberedSessionError;

/// The former name of [`InvalidRememberedSessionError`].
pub type InvalidRememberedSession = InvalidRememberedSessionError;

/// Why a remembered selection could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RememberedSessionError {
    /// What is on disk is not a remembered selection.
    #[error(transparent)]
    Invalid(#[from] InvalidRememberedSessionError),
    /// This store was opened read-only.
    #[error("this store was opened read-only")]
    ReadOnly,
    /// The home directory is not one the runtime may write under.
    #[error("the remembered selection could not be reached")]
    Unavailable,
    /// The file could not be replaced.
    #[error("the remembered selection could not be replaced")]
    Replace,
}

/// The name of the file holding one workspace's remembered selection.
#[must_use]
pub fn remembered_session_filename(workspace_root: &WorkspaceRoot) -> LeafName {
    let digest = ContentHash::of(workspace_root.as_str().as_bytes());
    LeafName::new(digest.to_string()).expect("a hex digest names an entry")
}

/// Reads the session id a workspace remembered.
///
/// # Errors
///
/// Returns [`InvalidRememberedSessionError`] when the bytes are too short, too long,
/// do not end in a newline, or do not name a session.
pub fn parse_remembered_session_id(bytes: &[u8]) -> Result<SessionId, InvalidRememberedSessionError> {
    if bytes.len() < 2 || bytes.len() > MAX_REMEMBERED_BYTES || bytes[bytes.len() - 1] != b'\n' {
        return Err(InvalidRememberedSessionError);
    }
    let id = std::str::from_utf8(&bytes[..bytes.len() - 1]).map_err(|_| InvalidRememberedSessionError)?;
    SessionId::new(id).map_err(|_| InvalidRememberedSessionError)
}

/// Writes the session id a workspace remembered.
///
/// # Errors
///
/// Returns [`InvalidRememberedSessionError`] when the id does not name a session or
/// the encoded selection would exceed the ceiling.
pub fn format_remembered_session_id(session_id: &SessionId) -> Result<Vec<u8>, InvalidRememberedSessionError> {
    let mut bytes = session_id.as_str().as_bytes().to_vec();
    if bytes.len() + 1 > MAX_REMEMBERED_BYTES {
        return Err(InvalidRememberedSessionError);
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Reads a remembered selection from a file that is already open.
///
/// # Errors
///
/// Returns [`InvalidRememberedSessionError`] when what the file holds is not a
/// remembered selection.
pub async fn read_remembered_session_file(
    file: &dyn PrivateFileHandle,
) -> Result<SessionId, InvalidRememberedSessionError> {
    let stat = file.stat().await.map_err(|_| InvalidRememberedSessionError)?;
    if !stat.is_lone_file() || stat.mode.bits() != Mode::PRIVATE_FILE.bits() || stat.size > MAX_REMEMBERED_BYTES as u64
    {
        return Err(InvalidRememberedSessionError);
    }
    let bytes = file
        .read_all(stat.size as usize)
        .await
        .map_err(|_| InvalidRememberedSessionError)?;
    parse_remembered_session_id(&bytes)
}

impl SessionStore {
    /// The session this workspace last continued, if one was remembered.
    ///
    /// Reading never creates profile state or enumerates sessions.
    ///
    /// # Errors
    ///
    /// See [`RememberedSessionError`]. A home with no remembered selection yet
    /// is [`Ok(None)]`, not a failure.
    pub async fn read_remembered_session_id(
        &self,
        home: &PrivateStore,
    ) -> Result<Option<SessionId>, RememberedSessionError> {
        let Some(continue_dir) = open_remembered_directory(home, false).await? else {
            return Ok(None);
        };
        let name = remembered_session_filename(self.workspace_root());
        let Some(stat) = continue_dir
            .handle()
            .stat_child(&name)
            .await
            .map_err(|_| RememberedSessionError::Unavailable)?
        else {
            return Ok(None);
        };
        if !matches!(stat.kind, FileKind::File) {
            return Err(RememberedSessionError::Invalid(InvalidRememberedSessionError));
        }
        let Some(file) = continue_dir
            .handle()
            .open_child_file(&name)
            .await
            .map_err(|_| RememberedSessionError::Unavailable)?
        else {
            return Ok(None);
        };
        read_remembered_session_file(file.as_ref())
            .await
            .map(Some)
            .map_err(RememberedSessionError::Invalid)
    }

    /// Publishes one interactive selection for this workspace.
    ///
    /// Conversation writes retain their own lock.
    ///
    /// # Errors
    ///
    /// See [`RememberedSessionError`].
    pub async fn remember_session_id(
        &self,
        home: &PrivateStore,
        session_id: &SessionId,
    ) -> Result<(), RememberedSessionError> {
        if !matches!(self.root().mode(), OpenMode::Writable) {
            return Err(RememberedSessionError::ReadOnly);
        }
        let continue_dir = open_remembered_directory(home, true)
            .await?
            .ok_or(RememberedSessionError::Unavailable)?;
        let bytes = format_remembered_session_id(session_id)?;
        let name = remembered_session_filename(self.workspace_root());
        continue_dir
            .replace(&name, &bytes)
            .await
            .map_err(|_| RememberedSessionError::Replace)?;
        Ok(())
    }
}

async fn open_remembered_directory(
    home: &PrivateStore,
    create: bool,
) -> Result<Option<PrivateStore>, RememberedSessionError> {
    let profile_name = home.profile_directory();
    let continue_name = LeafName::new(CONTINUE_DIR).expect("a continue directory name");

    let profile = if create {
        Some(home.child(&profile_name).await.map_err(map_read_error)?)
    } else {
        home.existing_child(&profile_name).await.map_err(map_read_error)?
    };
    let Some(profile) = profile else {
        return Ok(None);
    };

    if !profile
        .handle()
        .stat()
        .await
        .map_err(|_| RememberedSessionError::Unavailable)?
        .is_private_dir()
    {
        return Err(RememberedSessionError::Unavailable);
    }

    let continue_dir = if create {
        profile.child(&continue_name).await.map_err(map_read_error)?
    } else {
        match profile.existing_child(&continue_name).await.map_err(map_read_error)? {
            Some(dir) => dir,
            None => return Ok(None),
        }
    };

    Ok(Some(continue_dir))
}

fn map_read_error(error: DurableError) -> RememberedSessionError {
    match error {
        DurableError::AccessDenied => RememberedSessionError::Replace,
        _ => RememberedSessionError::Unavailable,
    }
}

#[cfg(test)]
#[path = "remembered_session_tests.rs"]
mod tests;
