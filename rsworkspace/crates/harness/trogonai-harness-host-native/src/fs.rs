//! The real filesystem.
//!
//! Every method blocks the calling thread. The trait is async because a host may
//! answer from somewhere that has to be awaited, not because this one does; a
//! binary that runs an async runtime and cares about the difference wraps these
//! calls in whatever its runtime offers for blocking work.

use crate::private_state::{OpenDirError, open_private_dir};
use rustix::fs::{Mode, OFlags};
use std::fs;
use std::io;
use std::io::Write as _;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use trogonai_harness_host::private_state::{DurableError, LeafName, PrivateStore};

use async_trait::async_trait;
use trogonai_harness_host::{DirectoryBatch, DirectoryCoverage, DirectoryEntryLimit, FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;

/// Read and write access to the machine's own filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeFileSystem;

impl NativeFileSystem {
    #[cfg(unix)]
    async fn private_file_target(
        path: &Path,
    ) -> Result<
        (
            trogonai_harness_host::private_state::PrivateStore,
            trogonai_harness_host::private_state::LeafName,
        ),
        trogonai_harness_host::private_state::DurableError,
    > {
        let parent = path.parent().ok_or(DurableError::PathUnsafe)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(DurableError::PathUnsafe)?;
        if name == ".trogonai-private-mutation.lock" {
            return Err(DurableError::PathUnsafe);
        }
        let name = LeafName::new(name).map_err(|_| DurableError::PathUnsafe)?;
        let dir = open_private_dir(parent).map_err(|error| match error {
            OpenDirError::Host(failure) => DurableError::NotWritten(failure),
            OpenDirError::NotAbsolute(_) | OpenDirError::Traversal(_) | OpenDirError::Symlink { .. } => {
                DurableError::PathUnsafe
            }
        })?;
        if !dir.stat().await.map_err(DurableError::NotWritten)?.is_private_dir() {
            return Err(DurableError::PermissionsUnsupported);
        }
        Ok((PrivateStore::new(dir), name))
    }
    /// A filesystem that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Writes a file so that a reader sees either the whole new contents or the
    /// whole old ones, never a half-written file.
    ///
    /// Mirrors `io.writeFileAtomic`: write a sibling temporary, flush it to the
    /// device, then rename it over the target. The temporary is removed when any
    /// step before the rename fails, so a failed write leaves nothing behind.
    ///
    /// A target that exists and denies writing is refused before the temporary
    /// is created, because a rename would replace it regardless of its mode and
    /// the caller asked to write the file, not to unlink it.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the target cannot be replaced.
    pub fn write_atomic(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        let permissions = self.replaceable_target_permissions(path)?;
        self.replace_through_temporary(path, permissions, |file| io::Write::write_all(file, contents))
    }

    /// Copies a file over another so that a reader sees either the whole source
    /// or the whole previous target.
    ///
    /// Mirrors `io.copyFileAtomic`. The copy carries the source's permissions,
    /// which is what makes copying an executable produce an executable.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the source cannot be read or the target cannot
    /// be replaced.
    pub fn copy_atomic(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        let mut source = fs::File::open(from).map_err(|error| translate(from, &error))?;
        let source_metadata = source.metadata().map_err(|error| translate(from, &error))?;
        if !source_metadata.is_file() {
            return Err(FsError::WrongKind(from.to_path_buf()));
        }
        self.replaceable_target_permissions(to)?;
        self.replace_through_temporary(to, Some(source_metadata.permissions()), |file| {
            io::copy(&mut source, file).map(|_| ())
        })
    }

    /// Creates a directory and every missing directory above it.
    ///
    /// Mirrors `io.makeDirRecursive`. A path that already names a directory is
    /// success, which is what makes this safe to call before every write to a
    /// directory that usually exists.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when a component cannot be created.
    pub fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        fs::create_dir_all(path).map_err(|error| translate(path, &error))
    }

    /// The permissions a replacement should carry, having established that the
    /// target may be replaced at all.
    fn replaceable_target_permissions(&self, path: &Path) -> Result<Option<fs::Permissions>, FsError> {
        let Ok(existing) = fs::metadata(path) else {
            return Ok(None);
        };
        if !existing.is_file() {
            return Ok(None);
        }
        if existing.permissions().readonly() {
            return Err(FsError::PermissionDenied(path.to_path_buf()));
        }
        Ok(Some(existing.permissions()))
    }

    fn replace_through_temporary(
        &self,
        path: &Path,
        permissions: Option<fs::Permissions>,
        fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
    ) -> Result<(), FsError> {
        let temporary = temporary_sibling(path);
        let outcome = write_temporary(&temporary, permissions, fill).and_then(|()| fs::rename(&temporary, path));
        if let Err(error) = outcome {
            let _ = fs::remove_file(&temporary);
            return Err(translate(path, &error));
        }
        Ok(())
    }
}

fn write_temporary(
    temporary: &Path,
    permissions: Option<fs::Permissions>,
    fill: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    let mut file = fs::File::create(temporary)?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)?;
    }
    fill(&mut file)?;
    file.sync_all()
}

/// A name next to the target that nothing else is using.
fn temporary_sibling(path: &Path) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".tmp.{stamp}"));
    PathBuf::from(name)
}

/// What the platform's error means to a caller that only knows [`FsError`].
fn translate(path: &Path, error: &io::Error) -> FsError {
    let path = path.to_path_buf();
    if out_of_descriptors(error) {
        return FsError::OutOfDescriptors(path);
    }
    match error.kind() {
        io::ErrorKind::NotFound => FsError::NotFound(path),
        io::ErrorKind::PermissionDenied => FsError::PermissionDenied(path),
        io::ErrorKind::IsADirectory | io::ErrorKind::NotADirectory => FsError::WrongKind(path),
        io::ErrorKind::AlreadyExists => FsError::AlreadyExists(path),
        io::ErrorKind::DirectoryNotEmpty => FsError::NotEmpty(path),
        _ => FsError::Other {
            path,
            message: error.to_string(),
        },
    }
}

/// Whether the process or the system has no descriptor left for an open.
fn out_of_descriptors(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        let raw = error.raw_os_error();
        raw == Some(rustix::io::Errno::MFILE.raw_os_error()) || raw == Some(rustix::io::Errno::NFILE.raw_os_error())
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

fn collect_directory_batch<T>(
    entries: impl IntoIterator<Item = io::Result<T>>,
    limit: DirectoryEntryLimit,
    mut path_of: impl FnMut(T) -> PathBuf,
) -> io::Result<DirectoryBatch> {
    let mut paths = Vec::new();
    let mut coverage = DirectoryCoverage::Complete;
    for entry in entries {
        let entry = entry?;
        if paths.len() == limit.get() {
            coverage = DirectoryCoverage::Limited;
            break;
        }
        paths.push(path_of(entry));
    }
    paths.sort();
    Ok(DirectoryBatch::new(paths, coverage))
}

/// Opens a regular file for reading, refusing anything else without waiting
/// on it.
///
/// Opening a FIFO for reading blocks until a writer arrives, so a reader that
/// walks a workspace and meets one would hang there. `O_NONBLOCK` makes the
/// open return, the descriptor's own type decides whether it is read, and the
/// flag is cleared so the reads that follow behave like reads.
#[cfg(unix)]
fn open_regular_for_reading(path: &Path) -> Result<fs::File, FsError> {
    let errno = |errno: rustix::io::Errno| translate(path, &io::Error::from(errno));
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::open(path, flags, Mode::empty())
        .map(fs::File::from)
        .map_err(errno)?;
    let metadata = file.metadata().map_err(|error| translate(path, &error))?;
    if !metadata.is_file() {
        return Err(FsError::WrongKind(path.to_path_buf()));
    }
    let current = rustix::fs::fcntl_getfl(&file).map_err(errno)?;
    rustix::fs::fcntl_setfl(&file, current - OFlags::NONBLOCK).map_err(errno)?;
    Ok(file)
}

/// Opens a regular file for reading, refusing anything else.
#[cfg(not(unix))]
fn open_regular_for_reading(path: &Path) -> Result<fs::File, FsError> {
    let file = fs::File::open(path).map_err(|error| translate(path, &error))?;
    let metadata = file.metadata().map_err(|error| translate(path, &error))?;
    if !metadata.is_file() {
        return Err(FsError::WrongKind(path.to_path_buf()));
    }
    Ok(file)
}

#[async_trait]
impl FileSystem for NativeFileSystem {
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        NativeFileSystem::create_dir_all(self, path)
    }

    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        fs::read(path).map_err(|error| translate(path, &error))
    }

    /// Stops reading at the ceiling instead of reading past it and forgetting.
    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        let file = open_regular_for_reading(path)?;
        let mut bytes = Vec::new();
        file.take(limit as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| translate(path, &error))?;
        Ok(bytes)
    }

    async fn read_prefix_bounded(
        &self,
        path: &Path,
        limit: trogonai_harness_host::FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        self.read_prefix(path, limit.get()).await
    }

    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        let mut file = open_regular_for_reading(path)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| translate(path, &error))?;
        let mut bytes = Vec::new();
        file.take(len as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| translate(path, &error))?;
        Ok(bytes)
    }

    async fn read_range_bounded(
        &self,
        path: &Path,
        offset: u64,
        limit: trogonai_harness_host::FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        let mut file = open_regular_for_reading(path)?;
        let size = file.metadata().map_err(|error| translate(path, &error))?.len();
        if limit.get() == 0 || offset >= size {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| translate(path, &error))?;
        let mut bytes = Vec::new();
        file.take(limit.get() as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| translate(path, &error))?;
        Ok(bytes)
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        fs::write(path, contents).map_err(|error| translate(path, &error))
    }

    #[cfg(unix)]
    #[expect(clippy::expect_used, reason = "a fixed ASCII file name is always a valid leaf")]
    async fn lock_private_file_mutation(
        &self,
        path: &Path,
        within: std::time::Duration,
    ) -> Result<trogonai_harness_host::private_state::PrivateFileLock, trogonai_harness_host::private_state::LockError>
    {
        let (store, name) = Self::private_file_target(path).await?;
        store.check_replaceable(&name).await?;
        store
            .lock(
                &LeafName::new(".trogonai-private-mutation.lock").expect("fixed leaf"),
                within,
                &crate::clock::SystemClock::new(),
                &crate::clock::BlockingTimer,
                &trogonai_harness_host::CancelToken::new(),
            )
            .await
    }

    #[cfg(unix)]
    async fn validate_private_file_mutation(
        &self,
        path: &Path,
    ) -> Result<(), trogonai_harness_host::private_state::DurableError> {
        let (store, name) = Self::private_file_target(path).await?;
        store.check_replaceable(&name).await
    }

    #[cfg(unix)]
    async fn replace_private_file(
        &self,
        path: &Path,
        contents: &[u8],
    ) -> Result<(), trogonai_harness_host::private_state::DurableError> {
        let (store, name) = Self::private_file_target(path).await?;
        store.replace(&name, contents).await
    }

    /// Carries the source's permission bits onto the copy.
    ///
    /// The trait's default does nothing, which is right for a host with no
    /// notion of permission bits and wrong for this one: the upgrade path
    /// installs a new trogonai by reading the bytes and writing them under a fresh
    /// name, and a file this host creates is not executable. Without this the
    /// installed binary would not run.
    async fn copy_permissions(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        let permissions = fs::metadata(from)
            .map_err(|error| translate(from, &error))?
            .permissions();
        fs::set_permissions(to, permissions).map_err(|error| translate(to, &error))
    }

    async fn append(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| translate(path, &error))?;
        file.write_all(contents).map_err(|error| translate(path, &error))
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        let metadata = fs::metadata(path).map_err(|error| translate(path, &error))?;
        Ok(Metadata {
            is_dir: metadata.is_dir(),
            is_file: metadata.is_file(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    /// Children in sorted order, which the platform does not promise and the
    /// in-memory host does. A caller that reads a directory the same way twice
    /// should get the same answer whichever host is underneath it.
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        let mut children = Vec::new();
        for entry in fs::read_dir(path).map_err(|error| translate(path, &error))? {
            let entry = entry.map_err(|error| translate(path, &error))?;
            children.push(entry.path());
        }
        children.sort();
        Ok(children)
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        let entries = fs::read_dir(path).map_err(|error| translate(path, &error))?;
        collect_directory_batch(entries, limit, |entry| entry.path()).map_err(|error| translate(path, &error))
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        fs::remove_file(path).map_err(|error| translate(path, &error))
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        fs::remove_dir(path).map_err(|error| translate(path, &error))
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        fs::rename(from, to).map_err(|error| translate(from, &error))
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        // Darwin realpath can collapse file/.. even inside a symlink target.
        // Ask the kernel to traverse the original name before accepting that resolution.
        #[cfg(target_os = "macos")]
        fs::metadata(path).map_err(|error| translate(path, &error))?;
        fs::canonicalize(path).map_err(|error| translate(path, &error))
    }

    /// Reads the entry the name refers to, never the file at the end of a link.
    #[cfg(unix)]
    ///
    /// Read the way a directory handle reads it, creation time included, so an
    /// identity taken by path compares equal to one a handle later reports.
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        crate::directory::entry_identity(path)
    }

    /// Refuses, on a platform that cannot tell two files apart by number.
    ///
    /// This will not invent the other half: an identity that cannot distinguish two files is
    /// worse than none, because every comparison against it succeeds and the swap it exists to
    /// catch goes through.
    #[cfg(not(unix))]
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Other {
            path: path.to_path_buf(),
            message: "this platform does not report a file identity".to_owned(),
        })
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return Ok(None);
        };
        if !metadata.file_type().is_symlink() {
            return Ok(None);
        }
        fs::read_link(path).map(Some).map_err(|error| translate(path, &error))
    }
}

#[cfg(test)]
#[path = "fs_bounded_tests.rs"]
mod bounded_tests;

#[cfg(all(test, unix))]
#[path = "fs_memory_parity_tests.rs"]
mod memory_parity_tests;

#[cfg(test)]
#[path = "fs_prefix_tests.rs"]
mod prefix_tests;

#[cfg(test)]
#[path = "fs_range_tests.rs"]
mod range_tests;

#[cfg(test)]
mod tests;
