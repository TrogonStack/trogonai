//! Opening a private directory from an absolute path, rather than a child name.
//!
//! Reaching the filesystem this way is a syscall, so a crate compiled for
//! `wasm32-unknown-unknown` gets the seam and a do-nothing implementation; the
//! native host is the one with anywhere to open.

#[cfg(any(test, feature = "memory"))]
pub mod memory;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use crate::private_state::{HostFailureError, PrivateDirHandle};

/// Why an absolute path could not be opened as a private directory.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrivateStateError {
    /// This host has nowhere to open an absolute path.
    #[error("this host cannot open a directory from an absolute path")]
    Unsupported,
    /// The path was not absolute.
    #[error("{0} is not an absolute path")]
    NotAbsolute(PathBuf),
    /// The path names a component `.` or `..`.
    ///
    /// A `..` moves out of a directory the walk had just proven safe, so the
    /// path is refused rather than resolved.
    #[error("{0} moves through the tree with . or ..")]
    Traversal(PathBuf),
    /// A component of the path is a symlink.
    ///
    /// Names the whole path and the component that is the link, so the caller
    /// can retry with the resolved path.
    #[error("{}: {} is a symlink; use the resolved path instead", path.display(), link.display())]
    Symlink {
        /// The path that was being opened.
        path: PathBuf,
        /// The component of it that is a symlink.
        link: PathBuf,
    },
    /// The filesystem refused a step of the walk.
    #[error("{0}")]
    Host(HostFailureError),
}

/// Opens a fresh [`PrivateDirHandle`] at an absolute path.
#[async_trait]
pub trait PrivateRoots: Send + Sync {
    /// Opens `path` as a private directory, following no symlink to reach it.
    ///
    /// # Errors
    ///
    /// [`PrivateStateError::Unsupported`] on a host with nowhere to open,
    /// [`PrivateStateError::NotAbsolute`] for a relative path,
    /// [`PrivateStateError::Traversal`] for a path with a `.` or `..`
    /// component, and [`PrivateStateError::Host`] for anything the filesystem
    /// refused along the way, including [`HostFailureError::Symlink`] for a
    /// component that turned out to be a link.
    fn open_dir(&self, path: &Path) -> Result<Arc<dyn PrivateDirHandle>, PrivateStateError>;
}

/// Opens a selected profile's parent without changing existing ancestors.
///
/// # Errors
/// Returns an error for unsafe roots or refused host operations.
pub async fn open_profile_parent(
    roots: &dyn PrivateRoots,
    profile: &trogonai_harness_types::Profile,
    create: bool,
) -> Result<Option<Arc<dyn PrivateDirHandle>>, PrivateStateError> {
    let root = profile.root();
    if !root.is_absolute() && !root.to_str().is_some_and(|root| root.starts_with('/')) {
        return Err(PrivateStateError::NotAbsolute(root.to_path_buf()));
    }
    if root.to_str().is_none_or(|root| {
        root.chars().any(char::is_control) || root.split(['/', '\\']).any(|part| part == "." || part == "..")
    }) {
        return Err(PrivateStateError::Traversal(root.to_path_buf()));
    }
    let parent = root
        .parent()
        .filter(|_| root.file_name().is_some())
        .ok_or(PrivateStateError::Host(HostFailureError::WrongKind))?;
    let mut missing = Vec::new();
    let mut candidate = parent;
    let mut handle = loop {
        match roots.open_dir(candidate) {
            Ok(handle) => break handle,
            Err(PrivateStateError::Host(HostFailureError::NotFound)) if !create => return Ok(None),
            Err(PrivateStateError::Host(HostFailureError::NotFound)) => {
                let name = candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or(PrivateStateError::Host(HostFailureError::WrongKind))?;
                missing.push(
                    crate::LeafName::new(name).map_err(|_| PrivateStateError::Host(HostFailureError::WrongKind))?,
                );
                candidate = candidate
                    .parent()
                    .ok_or(PrivateStateError::Host(HostFailureError::NotFound))?;
            }
            Err(error) => return Err(error),
        }
    };
    for name in missing.into_iter().rev() {
        let opened = handle
            .open_or_create_child_dir(&name, crate::Mode::PRIVATE_DIR)
            .await
            .map_err(PrivateStateError::Host)?;
        if opened.was_created() {
            handle.sync().await.map_err(PrivateStateError::Host)?;
        }
        handle = opened.into_handle();
    }
    Ok(Some(handle))
}

/// A private-root seam for hosts with nowhere to open.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPrivateRoots;

#[async_trait]
impl PrivateRoots for NoPrivateRoots {
    fn open_dir(&self, _path: &Path) -> Result<Arc<dyn PrivateDirHandle>, PrivateStateError> {
        Err(PrivateStateError::Unsupported)
    }
}

#[cfg(test)]
mod tests;
