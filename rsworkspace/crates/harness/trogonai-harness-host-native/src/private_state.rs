//! Private state on a real filesystem.
//!
//! The rules live in [`trogonai_harness_host::private_state`]; this is the part that has to be
//! a syscall. Every name is resolved inside an already-open directory with
//! `O_NOFOLLOW`, so a symlink planted between the check and the write reaches
//! nothing: the handle is the directory, not a path that is looked up again on
//! every call.
//!
//! Unix only, and that is not a gap being deferred.

use std::any::Any;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use rustix::fs::{AtFlags, Mode as PosixMode, OFlags, RenameFlags};
use rustix::io::Errno;
use trogonai_harness_host::current_process::UserId;
use trogonai_harness_host::private_root::{PrivateRoots, PrivateStateError};
use trogonai_harness_host::private_state::{
    FileKind, HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat,
};

/// Why an absolute directory path could not be opened.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpenDirError {
    /// The path was relative.
    ///
    /// Resolving one would mean trusting the working directory, which is process
    /// state anything in the process can change.
    #[error("{0} is not an absolute path")]
    NotAbsolute(PathBuf),
    /// The path names a component `.` or `..`.
    ///
    /// A `..` moves out of the directory the walk had just proven safe, so the
    /// path is refused rather than resolved.
    #[error("{0} moves through the tree with . or ..")]
    Traversal(PathBuf),
    /// A component of the path is a symlink.
    ///
    /// The walk refuses links so that nothing redirects it, which includes a
    /// link the caller did not make, such as `/tmp` on macOS. The message names
    /// both paths so the caller can spell the path without the link.
    #[error("{}: {} is a symlink; use the resolved path instead", path.display(), link.display())]
    Symlink {
        /// The path that was being opened.
        path: PathBuf,
        /// The component of it that is a symlink.
        link: PathBuf,
    },
    /// The filesystem refused a step of the walk.
    #[error("{0}")]
    Host(#[from] HostFailureError),
}

/// Opens an absolute path as a private directory, following nothing on the way.
///
/// Each component is opened inside the previous one with `O_NOFOLLOW`, so a
/// symlink anywhere along the path fails the walk instead of redirecting it.
/// This is `openDirAbsoluteNoFollow`, and it is the only way into the trait
/// tree: everything below a returned handle is reached by [`LeafName`].
///
/// Nothing here needs it.
///
/// # Errors
///
/// [`OpenDirError::NotAbsolute`] for a relative path, [`OpenDirError::Traversal`]
/// for a path containing `.` or `..`, and [`OpenDirError::Host`] for anything the
/// filesystem refused, including [`HostFailureError::Symlink`] for a component that
/// turned out to be a link.
pub fn open_private_dir(path: &Path) -> Result<Arc<dyn PrivateDirHandle>, OpenDirError> {
    if !path.is_absolute() {
        return Err(OpenDirError::NotAbsolute(path.to_path_buf()));
    }

    let mut dir = open_root()?;
    let mut walked = PathBuf::from("/");
    for component in path.as_os_str().as_bytes().split(|byte| *byte == b'/') {
        if component.is_empty() {
            continue;
        }
        if component == b"." || component == b".." {
            return Err(OpenDirError::Traversal(path.to_path_buf()));
        }
        let name = OsStr::from_bytes(component);
        walked.push(name);
        dir = open_walked_dir(&dir, name, path, &walked)?;
    }
    Ok(Arc::new(NativePrivateDir { dir }))
}

/// Opens the parent of a selected profile without following links.
///
/// Read-only discovery returns `None` for missing parents. Writable discovery
/// creates only missing parent directories with private modes.
///
/// # Errors
/// Returns an error for an unsafe root or any refused path component.
pub fn open_profile_parent(
    profile: &trogonai_harness_types::Profile,
    actual_home: Option<&Path>,
    create: bool,
) -> Result<Option<Arc<dyn PrivateDirHandle>>, OpenDirError> {
    let root = profile.root();
    if root.to_str().is_none_or(|root| root.chars().any(char::is_control)) {
        return Err(OpenDirError::Host(HostFailureError::WrongKind));
    }
    if !root.is_absolute() {
        return Err(OpenDirError::NotAbsolute(root.to_path_buf()));
    }
    if root
        .as_os_str()
        .as_bytes()
        .split(|byte| *byte == b'/')
        .any(|part| part == b"." || part == b"..")
    {
        return Err(OpenDirError::Traversal(root.to_path_buf()));
    }
    let parent = root
        .parent()
        .filter(|_| root.file_name().is_some())
        .ok_or(OpenDirError::Host(HostFailureError::WrongKind))?;
    if actual_home.is_some_and(|home| home == root || matches!((std::fs::canonicalize(home), std::fs::canonicalize(root)), (Ok(home), Ok(root)) if home == root)) {
        return Err(OpenDirError::Host(HostFailureError::WrongKind));
    }
    match open_private_dir(root) {
        Ok(_) | Err(OpenDirError::Host(HostFailureError::NotFound)) => {}
        Err(error) => return Err(error),
    }
    let mut dir = open_root()?;
    let mut walked = PathBuf::from("/");
    for component in parent.as_os_str().as_bytes().split(|byte| *byte == b'/') {
        if component.is_empty() {
            continue;
        }
        let name = OsStr::from_bytes(component);
        walked.push(name);
        dir = match open_child_dir(&dir, name) {
            Ok(child) => child,
            Err(HostFailureError::NotFound) if !create => return Ok(None),
            Err(HostFailureError::Symlink) => {
                return Err(OpenDirError::Symlink {
                    path: root.to_path_buf(),
                    link: walked,
                });
            }
            Err(HostFailureError::NotFound) => {
                let created = match rustix::fs::mkdirat(&dir, name, posix_mode(Mode::PRIVATE_DIR)) {
                    Ok(()) => true,
                    Err(Errno::EXIST) => false,
                    Err(error) => return Err(translate_errno(error).into()),
                };
                let child = open_child_dir(&dir, name)?;
                if created {
                    set_mode(&child, Mode::PRIVATE_DIR)?;
                    rustix::fs::fsync(&dir).map_err(translate_errno)?;
                }
                child
            }
            Err(error) => return Err(error.into()),
        };
    }
    Ok(Some(Arc::new(NativePrivateDir { dir })))
}

fn open_root() -> Result<File, HostFailureError> {
    rustix::fs::open("/", dir_flags(), PosixMode::empty())
        .map(File::from)
        .map_err(translate_errno)
}

/// Opens one component of a walk, naming the whole path and the component when a link is in the way.
fn open_walked_dir(parent: &File, name: &OsStr, path: &Path, walked: &Path) -> Result<File, OpenDirError> {
    open_child_dir(parent, name).map_err(|failure| match failure {
        HostFailureError::Symlink => OpenDirError::Symlink {
            path: path.to_path_buf(),
            link: walked.to_path_buf(),
        },
        other => OpenDirError::Host(other),
    })
}

fn open_child_dir(parent: &File, name: &OsStr) -> Result<File, HostFailureError> {
    match rustix::fs::openat(parent, name, dir_flags(), PosixMode::empty()) {
        Ok(opened) => Ok(File::from(opened)),
        // With `O_DIRECTORY`, a symlink is reported as `ENOTDIR` on some
        // platforms and as a loop on others, so ask what the name is before
        // reporting the wrong kind.
        Err(Errno::NOTDIR) => match rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(raw) if rustix::fs::FileType::from_raw_mode(raw.st_mode) == rustix::fs::FileType::Symlink => {
                Err(HostFailureError::Symlink)
            }
            _ => Err(HostFailureError::WrongKind),
        },
        Err(error) => Err(translate_errno(error)),
    }
}

const fn dir_flags() -> OFlags {
    OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
}

/// A directory on the real filesystem, held open.
#[derive(Debug)]
pub struct NativePrivateDir {
    dir: File,
}

impl NativePrivateDir {
    /// Wraps an already-open directory.
    ///
    /// The caller vouches for how it was opened, exactly as `VerifiedDir` does
    /// for the directory it is handed.
    #[must_use]
    pub const fn from_open_dir(dir: File) -> Self {
        Self { dir }
    }
}

#[async_trait]
impl PrivateDirHandle for NativePrivateDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        stat_of(&self.dir)
    }

    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        match rustix::fs::statat(&self.dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(raw) => Ok(Some(stat_from_raw(&raw))),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(translate_errno(error)),
        }
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        set_mode(&self.dir, mode)
    }

    /// Flushes the directory's names.
    ///
    /// `fsync` rather than [`File::sync_all`]: on Darwin the latter asks for
    /// `F_FULLFSYNC`, which is about a file's data reaching the platter and is
    /// not what a directory entry needs.
    async fn sync(&self) -> Result<(), HostFailureError> {
        rustix::fs::fsync(&self.dir).map_err(translate_errno)
    }

    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        let entries = rustix::fs::Dir::read_from(&self.dir).map_err(translate_errno)?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(translate_errno)?;
            let Ok(name) = std::str::from_utf8(entry.file_name().to_bytes()) else {
                continue;
            };
            if let Ok(leaf) = LeafName::new(name) {
                names.push(leaf);
            }
        }
        Ok(names)
    }

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        let created = match rustix::fs::mkdirat(&self.dir, name.as_str(), posix_mode(mode)) {
            Ok(()) => true,
            Err(Errno::EXIST) => false,
            Err(error) => return Err(translate_errno(error)),
        };
        let dir = open_child_dir(&self.dir, OsStr::new(name.as_str()))?;
        if created {
            // `mkdirat` is filtered by the umask, so the mode asked for is not
            // the mode that lands. Private state is checked for exactly 0700
            // afterwards, so it has to be set rather than requested.
            set_mode(&dir, mode)?;
        }
        let handle: Arc<dyn PrivateDirHandle> = Arc::new(Self { dir });
        Ok(if created {
            Opened::Created(handle)
        } else {
            Opened::Existing(handle)
        })
    }

    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        match create_exclusive(&self.dir, name.as_str(), mode) {
            Ok(file) => Ok(Opened::Created(Box::new(NativePrivateFile { file }))),
            Err(HostFailureError::AlreadyExists) => {
                let file = open_existing_file(&self.dir, name.as_str())?;
                Ok(Opened::Existing(Box::new(NativePrivateFile { file })))
            }
            Err(error) => Err(error),
        }
    }

    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        match open_child_dir(&self.dir, OsStr::new(name.as_str())) {
            Ok(dir) => Ok(Some(Arc::new(Self { dir }))),
            Err(HostFailureError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        match open_existing_file_for_reading(&self.dir, name.as_str()) {
            Ok(file) => Ok(Some(Box::new(NativePrivateFile { file }))),
            Err(HostFailureError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        match open_existing_file(&self.dir, name.as_str()) {
            Ok(file) => Ok(Some(Box::new(NativePrivateFile { file }))),
            Err(HostFailureError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        match open_linked_file_for_reading(&self.dir, name.as_str()) {
            Ok(file) => Ok(Some(Box::new(NativePrivateFile { file }))),
            Err(HostFailureError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        match open_linked_file(&self.dir, name.as_str()) {
            Ok(file) => Ok(Some(Box::new(NativePrivateFile { file }))),
            Err(HostFailureError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "a leaf name with a dot prefix and an ASCII suffix is still a leaf"
    )]
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        let name =
            LeafName::new(format!(".{base}.tmp.{}", random_suffix()?)).expect("a leaf name with a leaf name inside it");
        let file = create_exclusive(&self.dir, name.as_str(), mode)?;
        Ok((name, Box::new(NativePrivateFile { file })))
    }

    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        rustix::fs::renameat(&self.dir, from.as_str(), &self.dir, to.as_str()).map_err(translate_errno)
    }

    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        rustix::fs::renameat_with(&self.dir, from.as_str(), &self.dir, to.as_str(), RenameFlags::NOREPLACE)
            .map_err(translate_errno)
    }

    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        let Some(target) = (into.host_dir() as &dyn Any).downcast_ref::<Self>() else {
            return Err(HostFailureError::Other(
                "the directory moved into is not this host's".to_owned(),
            ));
        };
        rustix::fs::renameat(&self.dir, from.as_str(), &target.dir, to.as_str()).map_err(translate_errno)
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        match rustix::fs::unlinkat(&self.dir, name.as_str(), AtFlags::empty()) {
            Ok(()) => Ok(()),
            // Unlinking a directory is EISDIR on Linux and EPERM on Darwin, so
            // the kind is asked by retrying rather than by a second stat that
            // the entry could change underneath.
            Err(error @ (Errno::ISDIR | Errno::PERM)) => {
                rustix::fs::unlinkat(&self.dir, name.as_str(), AtFlags::REMOVEDIR).map_err(|removal| match removal {
                    Errno::NOTEMPTY => HostFailureError::NotEmpty,
                    _ => translate_errno(error),
                })
            }
            Err(error) => Err(translate_errno(error)),
        }
    }
}

/// A file in a private directory, held open.
#[derive(Debug)]
pub struct NativePrivateFile {
    file: File,
}

#[async_trait]
impl PrivateFileHandle for NativePrivateFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        stat_of(&self.file)
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        set_mode(&self.file, mode)
    }

    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        let mut source = &self.file;
        source.seek(SeekFrom::Start(0)).map_err(translate_io)?;
        let mut bytes = Vec::new();
        // One byte past the limit, so a file that exactly fits still reads and a
        // file that does not is known to be too long without reading all of it.
        let read = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
        source.take(read).read_to_end(&mut bytes).map_err(translate_io)?;
        if bytes.len() > limit {
            return Err(HostFailureError::TooLarge);
        }
        Ok(bytes)
    }

    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        let mut source = &self.file;
        source.seek(SeekFrom::Start(offset)).map_err(translate_io)?;
        let mut bytes = Vec::new();
        source
            .take(u64::try_from(len).unwrap_or(u64::MAX))
            .read_to_end(&mut bytes)
            .map_err(translate_io)?;
        Ok(bytes)
    }

    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.file.set_len(0).map_err(translate_io)?;
        self.file.seek(SeekFrom::Start(0)).map_err(translate_io)?;
        self.file.write_all(bytes).map_err(translate_io)
    }

    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.file.seek(SeekFrom::Start(offset)).map_err(translate_io)?;
        self.file.write_all(bytes).map_err(translate_io)
    }

    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        self.file.set_len(length).map_err(translate_io)
    }

    async fn sync(&self) -> Result<(), HostFailureError> {
        self.file.sync_all().map_err(translate_io)
    }

    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        match self.file.try_lock() {
            Ok(()) => Ok(true),
            Err(std::fs::TryLockError::WouldBlock) => Ok(false),
            Err(std::fs::TryLockError::Error(error)) => Err(translate_io(error)),
        }
    }

    fn unlock(&self) {
        let _ = self.file.unlock();
    }
}

/// Creates a file that was certainly not already there.
///
/// `O_EXCL` is what makes the answer trustworthy: a name that appears between a
/// check and a create would otherwise be opened instead of created, and for a
/// temporary file about to be renamed over a real one that is the whole attack.
fn create_exclusive(dir: &File, name: &str, mode: Mode) -> Result<File, HostFailureError> {
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::openat(dir, name, flags, posix_mode(mode))
        .map(File::from)
        .map_err(translate_errno)?;
    clear_nonblocking(&file)?;
    set_mode(&file, mode)?;
    Ok(file)
}

/// Opens a file that is already there without following the name to it.
///
/// This is `openExistingRegularFile` and `makeFileBlocking` together. `O_NONBLOCK` makes the open return, and clearing it afterwards means the reads and writes that follow behave like reads and writes.
///
/// That rule belongs to every host rather than this one, and `trogonai_harness_host::private_state` applies it to the [`Stat`] this handle answers with.
fn open_existing_file(dir: &File, name: &str) -> Result<File, HostFailureError> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::openat(dir, name, flags, PosixMode::empty())
        .map(File::from)
        .map_err(translate_errno)?;
    clear_nonblocking(&file)?;
    Ok(file)
}

/// Opens a file that is already there for reading and nothing else.
///
/// The non-blocking dance is the one [`open_existing_file`] explains.
fn open_existing_file_for_reading(dir: &File, name: &str) -> Result<File, HostFailureError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::openat(dir, name, flags, PosixMode::empty())
        .map(File::from)
        .map_err(translate_errno)?;
    clear_nonblocking(&file)?;
    Ok(file)
}

/// Opens a file that is already there for writing, following a link to it.
///
/// [`open_existing_file`] without `O_NOFOLLOW`, which is the whole of the
/// difference: the link is walked, the target is opened, and the link stays
/// where its owner put it. A target that is not a regular file is refused by
/// the open itself, since neither a directory nor a symlink loop can be opened
/// read-write.
fn open_linked_file(dir: &File, name: &str) -> Result<File, HostFailureError> {
    let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::openat(dir, name, flags, PosixMode::empty())
        .map(File::from)
        .map_err(translate_errno)?;
    clear_nonblocking(&file)?;
    Ok(file)
}

/// Opens a file that is already there for reading, following a link to it.
///
/// [`open_existing_file_for_reading`] without `O_NOFOLLOW`, so a settings file
/// somebody keeps in their dotfiles and links into the profile still reads.
fn open_linked_file_for_reading(dir: &File, name: &str) -> Result<File, HostFailureError> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let file = rustix::fs::openat(dir, name, flags, PosixMode::empty())
        .map(File::from)
        .map_err(translate_errno)?;
    clear_nonblocking(&file)?;
    Ok(file)
}

fn clear_nonblocking(file: &File) -> Result<(), HostFailureError> {
    let flags = rustix::fs::fcntl_getfl(file).map_err(translate_errno)?;
    rustix::fs::fcntl_setfl(file, flags - OFlags::NONBLOCK).map_err(translate_errno)
}

fn set_mode(file: &File, mode: Mode) -> Result<(), HostFailureError> {
    file.set_permissions(std::fs::Permissions::from_mode(mode.bits()))
        .map_err(translate_io)
}

fn stat_of(file: &File) -> Result<Stat, HostFailureError> {
    let metadata = file.metadata().map_err(translate_io)?;
    let file_type = metadata.file_type();
    Ok(Stat {
        kind: if file_type.is_file() {
            FileKind::File
        } else if file_type.is_dir() {
            FileKind::Directory
        } else if file_type.is_socket() {
            FileKind::Socket
        } else {
            FileKind::Other
        },
        links: metadata.nlink(),
        mode: Mode::new(metadata.mode()),
        size: metadata.len(),
        inode: metadata.ino(),
        device: metadata.dev(),
        modified_ns: nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
        changed_ns: nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
        owner: Some(UserId::new(metadata.uid())),
    })
}

/// A moment the host reports as whole seconds plus a remainder.
///
/// Kept apart from the seconds so a moment before the epoch is one moment
/// rather than a negative second and a positive remainder pulling opposite
/// ways: the host counts both from the same place, so they add.
/// Both halves are widened rather than taken as `i64`, because the widths
/// differ between Linux and Darwin the same way [`widen`]'s do.
fn nanoseconds(seconds: impl Into<i128>, remainder: impl Into<i128>) -> i128 {
    seconds.into() * 1_000_000_000 + remainder.into()
}

fn stat_from_raw(raw: &rustix::fs::Stat) -> Stat {
    let mode = widen(raw.st_mode);
    Stat {
        kind: match rustix::fs::FileType::from_raw_mode(raw.st_mode) {
            rustix::fs::FileType::RegularFile => FileKind::File,
            rustix::fs::FileType::Directory => FileKind::Directory,
            rustix::fs::FileType::Socket => FileKind::Socket,
            _ => FileKind::Other,
        },
        links: widen(raw.st_nlink),
        mode: Mode::new(u32::try_from(mode & 0o7777).unwrap_or(0)),
        size: u64::try_from(raw.st_size).unwrap_or(0),
        inode: raw.st_ino,
        device: widen_device(raw.st_dev),
        modified_ns: nanoseconds(raw.st_mtime, raw.st_mtime_nsec),
        changed_ns: nanoseconds(raw.st_ctime, raw.st_ctime_nsec),
        owner: Some(UserId::new(raw.st_uid)),
    }
}

/// Widens a stat field whose type differs between Linux and Darwin.
fn widen(value: impl Into<u64>) -> u64 {
    value.into()
}

/// Widens a device number, which one platform counts signed and the other not.
///
/// Darwin counts these in an `i32` and Linux in a `u64`, so no single `From`
/// covers both and [`widen`] cannot take it. Neither platform issues a negative
/// one, so `u64` is the width that holds either.
fn widen_device(value: impl Into<i128>) -> u64 {
    u64::try_from(value.into()).unwrap_or(0)
}

/// The nine permission bits, as the flags rustix names them.
///
/// Built one bit at a time rather than cast, because the raw mode is a different
/// width on each platform and a cast that compiles on one is a cast nobody
/// checked on the other.
fn posix_mode(mode: Mode) -> PosixMode {
    const BITS: [(u32, PosixMode); 9] = [
        (0o400, PosixMode::RUSR),
        (0o200, PosixMode::WUSR),
        (0o100, PosixMode::XUSR),
        (0o040, PosixMode::RGRP),
        (0o020, PosixMode::WGRP),
        (0o010, PosixMode::XGRP),
        (0o004, PosixMode::ROTH),
        (0o002, PosixMode::WOTH),
        (0o001, PosixMode::XOTH),
    ];
    BITS.iter()
        .filter(|(bit, _)| mode.bits() & bit != 0)
        .fold(PosixMode::empty(), |all, (_, flag)| all | *flag)
}

/// Sixteen bytes of entropy, spelled in hex.
///
/// Read from the kernel rather than derived from a clock or a counter: the name
/// has to be one another user cannot predict, because predicting it is how they
/// would get a handle on the file about to be renamed into place.
fn random_suffix() -> Result<String, HostFailureError> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(translate_io)?;
    Ok(trogonai_harness_types::hex::encode(&bytes))
}

fn translate_errno(error: Errno) -> HostFailureError {
    match error {
        Errno::NOENT => HostFailureError::NotFound,
        Errno::EXIST => HostFailureError::AlreadyExists,
        // `O_NOFOLLOW` reports a symlink as a loop, which is the platform's way
        // of saying the name would have been followed.
        Errno::LOOP => HostFailureError::Symlink,
        Errno::NOTDIR | Errno::ISDIR => HostFailureError::WrongKind,
        Errno::ACCESS | Errno::PERM => HostFailureError::PermissionDenied,
        other => HostFailureError::Other(other.to_string()),
    }
}

fn translate_io(error: std::io::Error) -> HostFailureError {
    Errno::from_io_error(&error).map_or_else(|| HostFailureError::Other(error.to_string()), translate_errno)
}

/// The [`PrivateRoots`] seam, wired to [`open_private_dir`].
#[derive(Debug, Clone, Copy, Default)]
pub struct NativePrivateRoots;

#[async_trait]
impl PrivateRoots for NativePrivateRoots {
    fn open_dir(&self, path: &Path) -> Result<Arc<dyn PrivateDirHandle>, PrivateStateError> {
        open_private_dir(path).map_err(|error| match error {
            OpenDirError::NotAbsolute(path) => PrivateStateError::NotAbsolute(path),
            OpenDirError::Traversal(path) => PrivateStateError::Traversal(path),
            OpenDirError::Symlink { path, link } => PrivateStateError::Symlink { path, link },
            OpenDirError::Host(failure) => PrivateStateError::Host(failure),
        })
    }
}

#[cfg(test)]
mod tests;
