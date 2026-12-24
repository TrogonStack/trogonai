//! File access.
//!
//! Paths arriving here are already resolved and admitted by the workspace and
//! permission layers; this trait is the raw capability, not the policy.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use async_trait::async_trait;
use trogonai_harness_types::FileIdentity;
use trogonai_harness_types::path::path_inside;

use crate::{DirectoryBatch, DirectoryEntryLimit, FileReadLimit};

/// A failed file operation.
#[derive(Debug, thiserror::Error)]
pub enum FsError {
    /// This host has no filesystem to answer from.
    #[error("this host cannot access the filesystem")]
    Unsupported,
    /// Nothing exists at the path.
    #[error("no such file: {0}")]
    NotFound(PathBuf),
    /// The host refused access.
    #[error("permission denied: {0}")]
    PermissionDenied(PathBuf),
    /// The path names a directory where a file was required, or vice versa.
    #[error("wrong file kind at {0}")]
    WrongKind(PathBuf),
    /// Contents were not valid UTF-8 for a text read.
    #[error("{0} is not valid UTF-8")]
    NotUtf8(PathBuf),
    /// Something is already there, and the caller asked not to replace it.
    #[error("already exists: {0}")]
    AlreadyExists(PathBuf),
    /// A directory still holds names, and the caller asked to remove it.
    #[error("directory not empty: {0}")]
    NotEmpty(PathBuf),
    /// The process or the system ran out of open files (`EMFILE`/`ENFILE`).
    ///
    /// Not a property of the path: the same open succeeds once descriptors
    /// are released, so a walk that meets it has not seen the rest of the
    /// tree and must not report what it found as the whole answer (#2561).
    #[error("too many open files opening {0}")]
    OutOfDescriptors(PathBuf),
    /// Anything the host reports that runtime does not model.
    #[error("{path}: {message}")]
    Other {
        /// Path involved.
        path: PathBuf,
        /// Host-supplied detail.
        message: String,
    },
}

/// What the host knows about a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    /// Whether the path names a directory.
    pub is_dir: bool,
    /// Whether the path names a regular file.
    ///
    /// Neither flag is the other's negation. A socket, a device node or a named
    /// pipe is neither, and a tool that reads one because it was not a directory
    /// blocks on a thing that will never answer.
    pub is_file: bool,
    /// Size in bytes.
    pub len: u64,
    /// Last modification time, when the host tracks it.
    pub modified: Option<SystemTime>,
}

/// Read and write access to a filesystem.
#[async_trait]
pub trait FileSystem: Send + Sync {
    /// Reads a whole file as bytes.
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError>;

    /// Reads at most `limit` bytes from the start of a file.
    ///
    /// A reader that will only ever look at the first few megabytes of a file says so here,
    /// rather than pulling a gigabyte into memory and discarding almost all of it.
    ///
    /// Provided so a host only has to implement the unbounded read, at the cost
    /// of the bound meaning nothing on that host. A host that can stop reading
    /// should override it, because that is the whole point.
    ///
    /// A short answer does not by itself mean the file was longer: a file can be
    /// exactly `limit` bytes. A caller that needs to know whether anything was
    /// left behind compares what came back against [`FileSystem::metadata`].
    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        let mut bytes = self.read(path).await?;
        bytes.truncate(limit);
        Ok(bytes)
    }

    /// Acquires at most the requested prefix bytes without a whole-file fallback.
    ///
    /// A zero limit still performs normal path and read validation. A successful
    /// prefix does not establish whether more bytes remain in the file.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::Unsupported`] unless the host implements bounded
    /// acquisition. The default calls neither `read` nor legacy `read_prefix`.
    async fn read_prefix_bounded(&self, _path: &Path, _limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }

    /// Reads at most `len` bytes starting `offset` bytes into a file.
    ///
    /// A reader that walks a large file in windows, to validate it or to hand it over a chunk
    /// at a time, needs to come back to a place it has already passed without holding
    /// everything between here and there.
    ///
    /// Provided so a host only has to implement the unbounded read, at the cost
    /// of the whole prefix being pulled into memory on that host. A host that
    /// can seek should override it, because that is the whole point.
    ///
    /// A short answer means the file ended, not that the read failed; an offset
    /// past the end is an empty answer rather than an error, because a caller
    /// walking to the end learns it has arrived the same way either time.
    ///
    /// A name that is not a regular file is [`FsError::WrongKind`]. A window
    /// has an offset only in a file, and opening a pipe to find that out would
    /// wait for a writer.
    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        let Ok(offset) = usize::try_from(offset) else {
            return Ok(Vec::new());
        };
        let Some(end) = offset.checked_add(len) else {
            return Err(FsError::Other {
                path: path.to_path_buf(),
                message: String::from("the requested range does not fit in memory"),
            });
        };
        let mut bytes = self.read_prefix(path, end).await?;
        if bytes.len() <= offset {
            return Ok(Vec::new());
        }
        bytes.drain(..offset);
        Ok(bytes)
    }

    /// Acquires at most `limit` bytes at `offset` without reading the preceding prefix.
    ///
    /// Zero and past-end offsets still validate path access and regular-file kind.
    /// A short successful answer means the file ended within the requested range.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::Unsupported`] unless the host implements bounded range
    /// acquisition. The default calls none of the legacy read methods.
    async fn read_range_bounded(&self, _path: &Path, _offset: u64, _limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }

    /// Writes a file, creating or truncating it.
    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError>;

    /// Serializes a private file's complete read-modify-publish operation.
    ///
    /// The guard locks a stable sibling identity that publication cannot replace.
    /// Hosts without this capability refuse rather than claiming exclusivity.
    async fn lock_private_file_mutation(
        &self,
        _path: &Path,
        _within: std::time::Duration,
    ) -> Result<crate::private_state::PrivateFileLock, crate::private_state::LockError> {
        Err(crate::private_state::LockError::Unsupported)
    }

    /// Checks whether a private file may be mutated without following links.
    ///
    /// This performs no writes. Hosts must refuse symbolic links, hardlinks,
    /// unsafe parents and non-files. A missing file in a safe parent is valid.
    /// The default refuses hosts without this capability.
    async fn validate_private_file_mutation(&self, _path: &Path) -> Result<(), crate::private_state::DurableError> {
        Err(crate::private_state::DurableError::PermissionsUnsupported)
    }

    /// Atomically replaces a lone private file without following links.
    ///
    /// The host rechecks the target, creates an exclusive private temporary,
    /// flushes it and renames it within the verified parent directory.
    /// [`crate::private_state::DurableError::NotWritten`] preserves old bytes;
    /// [`crate::private_state::DurableError::Indeterminate`] means publication
    /// happened but durability could not be confirmed. The default refuses.
    async fn replace_private_file(
        &self,
        _path: &Path,
        _contents: &[u8],
    ) -> Result<(), crate::private_state::DurableError> {
        Err(crate::private_state::DurableError::PermissionsUnsupported)
    }

    /// Adds `contents` to the end of a file, creating it when it is not there.
    ///
    /// Provided so a host only has to implement the whole-file path, but a run
    /// that spills its output writes to the same three files hundreds of times,
    /// and rewriting each of them from the start every time turns a long
    /// command's output into quadratic work. A host that can open a file for
    /// appending should say so by overriding this.
    async fn append(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        let mut existing = match self.read(path).await {
            Ok(bytes) => bytes,
            Err(FsError::NotFound(_)) => Vec::new(),
            Err(error) => return Err(error),
        };
        existing.extend_from_slice(contents);
        self.write(path, &existing).await
    }

    /// Describes a path.
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError>;

    /// Lists a directory's immediate children.
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError>;

    /// Acquires at most `limit` raw immediate-child paths.
    ///
    /// At most one additional child may be consumed to establish coverage; it
    /// is not retained. Hidden and non-UTF-8 names spend the same budget as
    /// other children. A limited batch need not be the globally sorted prefix.
    /// Iterator errors fail the acquisition instead of implying completeness.
    /// This bounds entries, not path bytes, elapsed time or kernel prefetch.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::Unsupported`] unless the host implements bounded
    /// acquisition. The default never falls back to eager enumeration.
    async fn read_dir_bounded(&self, _path: &Path, _limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        Err(FsError::Unsupported)
    }

    /// Removes a file.
    async fn remove(&self, path: &Path) -> Result<(), FsError>;

    /// Removes an empty directory.
    ///
    /// Separate from [`FileSystem::remove`] because the platform call is a
    /// different one: unlinking refuses a directory on every host the runtime runs on,
    /// so a caller that has just learned the path names a directory needs this
    /// rather than a refusal it cannot act on.
    ///
    /// Only an empty one. A directory that still holds something fails rather
    /// than taking its contents with it, which is the guarantee `delete_file`
    /// leans on when it refuses to remove a tree nobody asked it to remove.
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError>;

    /// Creates a directory and every missing directory above it.
    ///
    /// A path that already names a directory is success, which is what makes
    /// this safe to call before every write to a directory that usually exists.
    /// A path that names something other than a directory, a dangling link
    /// included, is [`FsError::AlreadyExists`], and one that goes through a
    /// file is [`FsError::WrongKind`]. Directories created before the refusal
    /// stay.
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError>;

    /// Carries `from`'s permission bits onto `to`.
    ///
    /// Copying a file byte for byte does not make the copy runnable, and the caller that cares
    /// is the one putting a newer runtime where the running runtime is.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host models permissions and could not read
    /// or apply them.
    async fn copy_permissions(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        Ok(())
    }

    /// Moves a file, replacing whatever `to` names.
    ///
    /// Replacing rather than refusing is what the platform call does, and a
    /// caller that wants the other behavior checks first. Undo depends on it:
    /// putting a moved file back means moving it over the name it came from.
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError>;

    /// Reads a whole file as text.
    ///
    /// Provided so hosts only implement the byte path, and every caller gets the
    /// same UTF-8 error rather than inventing its own.
    async fn read_to_string(&self, path: &Path) -> Result<String, FsError> {
        let bytes = self.read(path).await?;
        String::from_utf8(bytes).map_err(|_| FsError::NotUtf8(path.to_path_buf()))
    }

    /// Resolves a path to its real location, following every symlink.
    ///
    /// The permission layer matches rules against the path a call actually
    /// touches, not the path the model typed, and the two differ exactly where a
    /// symlink or a `..` is. Without this the workspace boundary is checked
    /// against a name rather than a location, which is the whole escape.
    ///
    /// Fails with [`FsError::NotFound`] when the path does not exist, which is
    /// how callers creating a file find the nearest existing ancestor.
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError>;

    /// The target of a symlink at `path`, without following it.
    ///
    /// `None` covers both "nothing is there" and "something is there and it is
    /// not a link", because every caller wants the same thing from those two:
    /// stop asking about links. A dangling symlink is the case this exists for,
    /// since [`FileSystem::canonicalize`] reports it as missing and a caller
    /// creating a file through it would write wherever the link points.
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError>;

    /// Which file the name currently points at, without following a final link.
    ///
    /// A name is not a file: between deciding a write is allowed and performing it, a directory
    /// on the path can be swapped for a link pointing somewhere nobody authorized. The device
    /// and inode pair is what survives that, so an authorization checked against an identity
    /// still means something at write time.
    ///
    /// Callers wanting the target ask about the canonical path instead.
    ///
    /// Takes a path rather than an open directory.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when nothing is there, when the host refuses, or when
    /// the host cannot tell files apart at all.
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError>;

    /// Whether anything exists at the path.
    async fn exists(&self, path: &Path) -> bool {
        self.metadata(path).await.is_ok()
    }

    /// Whether the name itself is taken, whatever it names.
    ///
    /// [`FileSystem::exists`] asks about the file at the end of the links; this
    /// asks about the entry the name refers to, which is the question a caller
    /// acting on a link itself has. A link pointing at nothing is an entry that
    /// exists and a file that does not, and the two answers differ there.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host refuses to answer at all.
    async fn entry_exists(&self, path: &Path) -> Result<bool, FsError> {
        if self.read_link(path).await?.is_some() {
            return Ok(true);
        }
        Ok(self.exists(path).await)
    }
}

/// Where the instruction-file link at `path` leads, when the agent may follow
/// it: the target must resolve inside the directory holding the link, or
/// inside `additional_authority` (the user's home, for the global rule).
/// `None` when it leads anywhere else or does not resolve.
///
/// The agent's instruction loader and the guidance lint both use this, so lint
/// checks exactly the instruction files the agent loads.
pub async fn contained_link_target(
    files: &dyn FileSystem,
    path: &Path,
    additional_authority: Option<&Path>,
) -> Option<PathBuf> {
    let authority = files.canonicalize(path.parent()?).await.ok()?;
    let target = files.canonicalize(path).await.ok()?;
    (path_inside(&authority, &target) || additional_authority.is_some_and(|home| path_inside(home, &target)))
        .then_some(target)
}

/// A filesystem seam for hosts with no filesystem to reach.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFileSystem;

#[async_trait]
impl FileSystem for NoFileSystem {
    async fn read(&self, _path: &Path) -> Result<Vec<u8>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn write(&self, _path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn metadata(&self, _path: &Path) -> Result<Metadata, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_dir(&self, _path: &Path) -> Result<Vec<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn remove_dir(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn rename(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::Unsupported)
    }

    async fn canonicalize(&self, _path: &Path) -> Result<PathBuf, FsError> {
        Err(FsError::Unsupported)
    }

    async fn read_link(&self, _path: &Path) -> Result<Option<PathBuf>, FsError> {
        Err(FsError::Unsupported)
    }

    async fn entry_identity(&self, _path: &Path) -> Result<FileIdentity, FsError> {
        Err(FsError::Unsupported)
    }
}

#[cfg(test)]
#[path = "fs_prefix_tests.rs"]
mod prefix_tests;

#[cfg(test)]
mod tests;
