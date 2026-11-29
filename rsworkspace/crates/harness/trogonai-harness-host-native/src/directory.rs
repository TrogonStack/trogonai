//! Directory handles on the real filesystem.
//!
//! Every call here is `*at`-relative to a descriptor the caller already holds,
//! so no component of the path is resolved twice. That is the whole point: a
//! name checked in one call and used in the next can be re-pointed in between,
//! and a descriptor cannot.
//!
//! Unix-only, because `openat` is what makes the property hold.

#[cfg(target_os = "linux")]
use rustix::fs::StatxFlags;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RawMode, RenameFlags, Stat};
use rustix::io::Errno;
use trogonai_harness_host::{
    Child, ChildEntry, Directory, DirectoryChildrenBatch, DirectoryCoverage, DirectoryEntryLimit, DirectoryTree,
    EntryState, FilePermissions, FinalSymlinkPolicy, FsError, HandlePathUnavailableError, Metadata, OpenedRegularFile,
    StagedFile,
};
use trogonai_harness_types::{FileBirth, FileIdentity, FileKind};

mod constants;
use constants::DEFAULT_DIR;

/// The machine's own directory tree.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeDirectoryTree;

impl NativeDirectoryTree {
    /// A tree that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl DirectoryTree for NativeDirectoryTree {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        let root = Path::new("/");
        let dir = rustix::fs::open(root, dir_flags(), Mode::empty()).map_err(|error| translate(root, error))?;
        Ok(Box::new(NativeDirectory {
            dir: File::from(dir),
            path: root.to_path_buf(),
        }))
    }
}

/// One open directory.
///
/// The path is carried for error messages only. It records where the handle was
/// opened, not where the descriptor now is, and nothing here consults it to
/// decide anything.
#[derive(Debug)]
pub struct NativeDirectory {
    dir: File,
    path: PathBuf,
}

impl NativeDirectory {
    /// Wraps a directory the caller already opened.
    ///
    /// The caller vouches for how it was opened, exactly as
    /// [`NativePrivateDir::from_open_dir`](crate::NativePrivateDir::from_open_dir)
    /// does.
    #[must_use]
    pub const fn from_open_dir(dir: File, path: PathBuf) -> Self {
        Self { dir, path }
    }

    /// What a name is, given that opening it as a directory refused to follow.
    ///
    /// Reached on two errnos rather than one because the platforms disagree on
    /// which they report for a link under `O_NOFOLLOW|O_DIRECTORY`: Darwin says
    /// `ENOTDIR`, and Linux says `ELOOP`. Both mean the same thing, and the
    /// stat that follows is what decides between a link and a plain file
    /// instead of the errno.
    fn unfollowed_child(&self, name: &str) -> Result<Child, FsError> {
        let raw = self.stat_child(name)?;
        if FileType::from_raw_mode(raw.st_mode) == FileType::Symlink {
            return Ok(Child::SymLink);
        }
        Err(FsError::WrongKind(self.path.join(name)))
    }

    /// What a listed name is, preferring what the listing already knew.
    ///
    /// `readdir` reports the kind on the filesystems that record it and reports
    /// nothing on the ones that do not, so a listing that trusted it alone would
    /// call every name on those filesystems unknown. Falling back to a stat
    /// costs one syscall on exactly those names.
    fn child_kind(&self, name: &str, listed: FileType) -> Result<FileKind, FsError> {
        match listed {
            FileType::RegularFile => Ok(FileKind::File),
            FileType::Directory => Ok(FileKind::Directory),
            FileType::Symlink => Ok(FileKind::SymLink),
            FileType::Unknown => Ok(kind_of(self.stat_child(name)?.st_mode)),
            _ => Ok(FileKind::Other),
        }
    }

    fn stat_child(&self, name: &str) -> Result<Stat, FsError> {
        rustix::fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| translate(&self.path.join(name), error))
    }

    fn observe_child(&self, name: &str) -> Result<Observed, FsError> {
        observe_at(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|error| translate(&self.path.join(name), error))
    }
}

#[async_trait]
impl Directory for NativeDirectory {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        self.dir
            .try_clone()
            .map(|dir| {
                Box::new(Self {
                    dir,
                    path: self.path.clone(),
                }) as Box<dyn Directory>
            })
            .map_err(|error| FsError::Other {
                path: self.path.clone(),
                message: error.to_string(),
            })
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        match rustix::fs::openat(&self.dir, name, dir_flags(), Mode::empty()) {
            Ok(dir) => Ok(Child::Directory(Box::new(Self {
                dir: File::from(dir),
                path: self.path.join(name),
            }))),
            Err(Errno::NOTDIR | Errno::LOOP) => self.unfollowed_child(name),
            Err(error) => Err(translate(&self.path.join(name), error)),
        }
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        Ok(self.observe_child(name)?.identity())
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        match rustix::fs::readlinkat(&self.dir, name, Vec::new()) {
            Ok(target) => Ok(PathBuf::from(OsStr::from_bytes(target.as_bytes()))),
            // A name that is not a link is not a failure of the platform, it is
            // an answer to the question asked.
            Err(Errno::INVAL) => Err(FsError::WrongKind(self.path.join(name))),
            Err(error) => Err(translate(&self.path.join(name), error)),
        }
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        // `read_from` duplicates the descriptor, so the listing walks a handle
        // of its own and the one this struct holds keeps its own offset.
        let dir = Dir::read_from(&self.dir).map_err(|error| translate(&self.path, error))?;
        let mut entries = Vec::new();
        for entry in dir {
            let entry = entry.map_err(|error| translate(&self.path, error))?;
            let Ok(name) = std::str::from_utf8(entry.file_name().to_bytes()) else {
                continue;
            };
            if name == "." || name == ".." {
                continue;
            }
            entries.push(ChildEntry {
                name: name.to_owned(),
                kind: self.child_kind(name, entry.file_type())?,
            });
        }
        Ok(entries)
    }

    async fn children_bounded(&self, limit: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        let dir = Dir::read_from(&self.dir).map_err(|error| translate(&self.path, error))?;
        collect_children_bounded(dir, limit, &self.path, |name, listed| self.child_kind(name, listed))
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        // `O_NONBLOCK` so a FIFO planted under a listed name cannot make this
        // wait for a writer, cleared afterwards so the read behaves like a read.
        // This is the dance `open_existing_file_for_reading` explains.
        let flags = OFlags::RDONLY
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC)
            .union(OFlags::NONBLOCK);
        let path = self.path.join(name);
        let file = match rustix::fs::openat(&self.dir, name, flags, Mode::empty()) {
            Ok(opened) => File::from(opened),
            // A link standing where the file was is refused rather than
            // followed, and the platforms disagree on which errno says so, just
            // as they do for `open_child`.
            Err(Errno::LOOP | Errno::NOTDIR) => return Err(FsError::WrongKind(path)),
            Err(error) => return Err(translate(&path, error)),
        };
        let raw = rustix::fs::fstat(&file).map_err(|error| translate(&path, error))?;
        if FileType::from_raw_mode(raw.st_mode) != FileType::RegularFile {
            return Err(FsError::WrongKind(path));
        }
        let current = rustix::fs::fcntl_getfl(&file).map_err(|error| translate(&path, error))?;
        rustix::fs::fcntl_setfl(&file, current - OFlags::NONBLOCK).map_err(|error| translate(&path, error))?;

        let mut bytes = Vec::new();
        file.take(limit as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| FsError::Other {
                path,
                message: error.to_string(),
            })?;
        Ok(bytes)
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        final_symlink: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let shown = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.path.join(path)
        };
        let stat_flags = if final_symlink == FinalSymlinkPolicy::NoFollow {
            AtFlags::SYMLINK_NOFOLLOW
        } else {
            AtFlags::empty()
        };
        let initial = rustix::fs::statat(&self.dir, path, stat_flags).map_err(|error| translate(&shown, error))?;
        if FileType::from_raw_mode(initial.st_mode) != FileType::RegularFile {
            return Err(FsError::WrongKind(shown));
        }

        let mut flags = OFlags::RDONLY.union(OFlags::CLOEXEC).union(OFlags::NONBLOCK);
        if final_symlink == FinalSymlinkPolicy::NoFollow {
            flags |= OFlags::NOFOLLOW;
        }
        let file = rustix::fs::openat(&self.dir, path, flags, Mode::empty())
            .map(File::from)
            .map_err(|error| translate(&shown, error))?;
        let opened = rustix::fs::fstat(&file).map_err(|error| translate(&shown, error))?;
        if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile {
            return Err(FsError::WrongKind(shown));
        }
        let current = rustix::fs::fcntl_getfl(&file).map_err(|error| translate(&shown, error))?;
        rustix::fs::fcntl_setfl(&file, current - OFlags::NONBLOCK).map_err(|error| translate(&shown, error))?;
        Ok(Box::new(NativeOpenedRegularFile { file, shown }))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        Ok(observe_fd(&self.dir)
            .map_err(|error| translate(&self.path, error))?
            .identity())
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        Ok(self.observe_child(name)?.state())
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        rustix::fs::mkdirat(&self.dir, name, mode_bits(DEFAULT_DIR))
            .map_err(|error| translate(&self.path.join(name), error))
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        rustix::fs::unlinkat(&self.dir, name, AtFlags::REMOVEDIR)
            .map_err(|error| translate(&self.path.join(name), error))
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        rustix::fs::unlinkat(&self.dir, name, AtFlags::empty()).map_err(|error| translate(&self.path.join(name), error))
    }

    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        // Read as well as write, because the content is read back through this
        // same handle before anything is renamed over the target.
        let flags = OFlags::RDWR
            .union(OFlags::CREATE)
            .union(OFlags::EXCL)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC);
        let path = self.path.join(name);
        let file = rustix::fs::openat(&self.dir, name, flags, mode_bits(permissions))
            .map_err(|error| translate(&path, error))?;
        Ok(Box::new(NativeStagedFile {
            file: File::from(file),
            path,
        }))
    }

    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.rename_child_to(from, self, to, true).await
    }

    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        let destination = destination
            .as_any()
            .downcast_ref::<Self>()
            .ok_or_else(|| FsError::Other {
                path: self.path.join(from),
                message: "directory capabilities came from different hosts".to_owned(),
            })?;
        let result = if replace {
            rustix::fs::renameat(&self.dir, from, &destination.dir, to)
        } else {
            rustix::fs::renameat_with(&self.dir, from, &destination.dir, to, RenameFlags::NOREPLACE)
        };
        result.map_err(|error| translate(&destination.path.join(to), error))
    }
}

trait DirectoryRecord {
    fn name_bytes(&self) -> &[u8];
    fn listed_kind(&self) -> FileType;
}

impl DirectoryRecord for rustix::fs::DirEntry {
    fn name_bytes(&self) -> &[u8] {
        self.file_name().to_bytes()
    }

    fn listed_kind(&self) -> FileType {
        self.file_type()
    }
}

fn collect_children_bounded<E: DirectoryRecord>(
    records: impl IntoIterator<Item = Result<E, Errno>>,
    limit: DirectoryEntryLimit,
    path: &Path,
    mut child_kind: impl FnMut(&str, FileType) -> Result<FileKind, FsError>,
) -> Result<DirectoryChildrenBatch, FsError> {
    let mut entries = Vec::new();
    let mut retained = 0;
    let mut administrative = [false; 2];
    for record in records {
        let record = record.map_err(|error| translate(path, error))?;
        let name = record.name_bytes();
        let administrative_index = match name {
            b"." => Some(0),
            b".." => Some(1),
            _ => None,
        };
        if let Some(index) = administrative_index {
            if std::mem::replace(&mut administrative[index], true) {
                return Err(FsError::Other {
                    path: path.to_path_buf(),
                    message: "directory iterator repeated an administrative entry".to_owned(),
                });
            }
            continue;
        }
        if retained == limit.get() {
            return Ok(DirectoryChildrenBatch::new(
                entries,
                retained,
                DirectoryCoverage::Limited,
            ));
        }
        retained += 1;
        let Ok(name) = std::str::from_utf8(name) else {
            continue;
        };
        entries.push(ChildEntry {
            name: name.to_owned(),
            kind: child_kind(name, record.listed_kind())?,
        });
    }
    Ok(DirectoryChildrenBatch::new(
        entries,
        retained,
        DirectoryCoverage::Complete,
    ))
}

/// A read-only regular file whose descriptor remains the source of truth.
#[derive(Debug)]
struct NativeOpenedRegularFile {
    file: File,
    shown: PathBuf,
}

#[async_trait]
impl OpenedRegularFile for NativeOpenedRegularFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        let metadata = self.file.metadata().map_err(|error| FsError::Other {
            path: self.shown.clone(),
            message: error.to_string(),
        })?;
        Ok(Metadata {
            is_dir: metadata.is_dir(),
            is_file: metadata.is_file(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        let mut bytes = vec![0_u8; limit];
        let mut filled = 0_usize;
        while filled < limit {
            let position = offset.saturating_add(u64::try_from(filled).unwrap_or(u64::MAX));
            let read = self
                .file
                .read_at(&mut bytes[filled..], position)
                .map_err(|error| FsError::Other {
                    path: self.shown.clone(),
                    message: error.to_string(),
                })?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        bytes.truncate(filled);
        Ok(bytes)
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        Ok(observe_fd(&self.file)
            .map_err(|error| translate(&self.shown, error))?
            .state())
    }

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        let metadata = self.file.metadata().map_err(|_| HandlePathUnavailableError)?;
        if !metadata.is_file() || metadata.nlink() == 0 {
            return Err(HandlePathUnavailableError);
        }
        let path = opened_file_path(&self.file)?;
        if !path.is_absolute() {
            return Err(HandlePathUnavailableError);
        }
        Ok(path)
    }
}

#[cfg(target_vendor = "apple")]
fn opened_file_path(file: &File) -> Result<PathBuf, HandlePathUnavailableError> {
    let path = rustix::fs::getpath(file).map_err(|_| HandlePathUnavailableError)?;
    Ok(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

#[cfg(target_os = "linux")]
fn opened_file_path(file: &File) -> Result<PathBuf, HandlePathUnavailableError> {
    let descriptor = PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
    let path = rustix::fs::readlink(descriptor, Vec::new()).map_err(|_| HandlePathUnavailableError)?;
    let bytes = path.as_bytes();
    if bytes.ends_with(b" (deleted)") {
        return Err(HandlePathUnavailableError);
    }
    Ok(PathBuf::from(OsStr::from_bytes(bytes)))
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
fn opened_file_path(_file: &File) -> Result<PathBuf, HandlePathUnavailableError> {
    Err(HandlePathUnavailableError)
}

/// One file created for staging, held open.
///
/// The path is carried for error messages only, exactly as
/// [`NativeDirectory`] carries its own. Every operation reaches the descriptor.
#[derive(Debug)]
struct NativeStagedFile {
    file: File,
    path: PathBuf,
}

#[async_trait]
impl StagedFile for NativeStagedFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        self.file.write_all(bytes).map_err(|error| FsError::Other {
            path: self.path.clone(),
            message: error.to_string(),
        })
    }

    async fn set_permissions(&mut self, permissions: FilePermissions) -> Result<(), FsError> {
        rustix::fs::fchmod(&self.file, mode_bits(permissions)).map_err(|error| translate(&self.path, error))
    }

    async fn sync(&mut self) -> Result<(), FsError> {
        self.file.sync_all().map_err(|error| FsError::Other {
            path: self.path.clone(),
            message: error.to_string(),
        })
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        Ok(observe_fd(&self.file)
            .map_err(|error| translate(&self.path, error))?
            .state())
    }

    async fn read_all(&self) -> Result<Vec<u8>, FsError> {
        let failed = |error: std::io::Error| FsError::Other {
            path: self.path.clone(),
            message: error.to_string(),
        };
        let mut handle = &self.file;
        handle.seek(SeekFrom::Start(0)).map_err(failed)?;
        let mut bytes = Vec::new();
        handle.read_to_end(&mut bytes).map_err(failed)?;
        Ok(bytes)
    }
}

const fn dir_flags() -> OFlags {
    OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC)
}

/// Reads which entry `path` names, without following a final link.
///
/// The identity this returns is the one every handle in this module reports
/// for the same entry, so a caller that resolved a path on its own can compare
/// what it holds against what a directory handle later finds.
///
/// # Errors
///
/// Returns [`FsError`] when the platform cannot stat the path.
pub fn entry_identity(path: &Path) -> Result<FileIdentity, FsError> {
    observe_at(rustix::fs::CWD, path, AtFlags::SYMLINK_NOFOLLOW)
        .map(|observed| observed.identity())
        .map_err(|error| translate(path, error))
}

/// One stat of one entry, in the fields an identity and a state are built from.
///
/// Every identity this module reports comes through here, so two reports of
/// the same entry agree field for field whichever call produced them, and the
/// birth time is read in the same call as the inode it belongs to.
struct Observed {
    device: u64,
    inode: u64,
    mode: RawMode,
    size: u64,
    names: u64,
    birth: FileBirth,
}

impl Observed {
    #[cfg_attr(
        target_os = "linux",
        expect(dead_code, reason = "Linux reads every entry through statx")
    )]
    fn from_stat(raw: &Stat) -> Self {
        Self {
            device: device_number(raw),
            inode: widen(raw.st_ino),
            mode: raw.st_mode,
            size: file_size(raw),
            names: widen(raw.st_nlink),
            birth: stat_birth(raw),
        }
    }

    #[cfg(target_os = "linux")]
    fn from_statx(raw: &rustix::fs::Statx) -> Self {
        // Without the bit the kernel left the field unfilled: the filesystem
        // records no creation time, or statx was emulated over plain stat.
        let birth = if rustix::fs::StatxFlags::from_bits_retain(raw.stx_mask).contains(rustix::fs::StatxFlags::BTIME) {
            FileBirth::At {
                seconds: raw.stx_btime.tv_sec,
                nanoseconds: raw.stx_btime.tv_nsec,
            }
        } else {
            FileBirth::Unreported
        };
        Self {
            // The same encoding `std` uses when it fills `st_dev` from statx.
            device: rustix::fs::makedev(raw.stx_dev_major, raw.stx_dev_minor),
            inode: raw.stx_ino,
            mode: RawMode::from(raw.stx_mode),
            size: raw.stx_size,
            names: u64::from(raw.stx_nlink),
            birth,
        }
    }

    fn identity(&self) -> FileIdentity {
        FileIdentity {
            device: self.device,
            inode: self.inode,
            kind: kind_of(self.mode),
            birth: self.birth,
        }
    }

    fn state(&self) -> EntryState {
        EntryState {
            identity: self.identity(),
            size: self.size,
            names: self.names,
            permissions: FilePermissions::from_mode(narrow(self.mode)),
        }
    }
}

/// Stats `path` under `dir` in one call.
///
/// Linux needs statx to report a creation time at all. Where the kernel or a
/// sandbox refuses statx, rustix falls back to plain stat and leaves the
/// birth bit clear, so the identity is still read but carries no birth.
#[cfg(target_os = "linux")]
fn observe_at<Fd: rustix::fd::AsFd, P: rustix::path::Arg>(dir: Fd, path: P, flags: AtFlags) -> Result<Observed, Errno> {
    rustix::fs::statx(dir, path, flags, StatxFlags::BASIC_STATS | StatxFlags::BTIME)
        .map(|raw| Observed::from_statx(&raw))
}

#[cfg(not(target_os = "linux"))]
fn observe_at<Fd: rustix::fd::AsFd, P: rustix::path::Arg>(dir: Fd, path: P, flags: AtFlags) -> Result<Observed, Errno> {
    rustix::fs::statat(dir, path, flags).map(|raw| Observed::from_stat(&raw))
}

/// Stats the entry a descriptor holds, which no rename can change.
#[cfg(target_os = "linux")]
fn observe_fd<Fd: rustix::fd::AsFd>(fd: Fd) -> Result<Observed, Errno> {
    observe_at(fd, "", AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW)
}

#[cfg(not(target_os = "linux"))]
fn observe_fd<Fd: rustix::fd::AsFd>(fd: Fd) -> Result<Observed, Errno> {
    rustix::fs::fstat(fd).map(|raw| Observed::from_stat(&raw))
}

fn kind_of(mode: RawMode) -> FileKind {
    match FileType::from_raw_mode(mode) {
        FileType::RegularFile => FileKind::File,
        FileType::Directory => FileKind::Directory,
        FileType::Symlink => FileKind::SymLink,
        _ => FileKind::Other,
    }
}

/// The creation time Darwin keeps in every stat.
#[cfg(target_vendor = "apple")]
fn stat_birth(raw: &Stat) -> FileBirth {
    match u32::try_from(raw.st_birthtime_nsec) {
        Ok(nanoseconds) => FileBirth::At {
            seconds: raw.st_birthtime,
            nanoseconds,
        },
        Err(_) => FileBirth::Unreported,
    }
}

/// Plain stat carries no creation time on the remaining platforms.
#[cfg(not(target_vendor = "apple"))]
#[cfg_attr(
    target_os = "linux",
    expect(dead_code, reason = "Linux reads every entry through statx")
)]
fn stat_birth(_: &Stat) -> FileBirth {
    FileBirth::Unreported
}

/// The device number, widened the way `std` widens it.
///
/// Darwin types it signed and Linux unsigned, so one arm converts and the other
/// casts. Matching `MetadataExt::dev` is the point: an identity read through a
/// handle and one read through a path have to be the same number, or the
/// comparison they exist for silently never matches.
#[cfg(target_vendor = "apple")]
#[expect(clippy::cast_sign_loss, reason = "matches how std widens st_dev")]
fn device_number(raw: &Stat) -> u64 {
    raw.st_dev as u64
}

#[cfg(not(target_vendor = "apple"))]
#[cfg_attr(
    target_os = "linux",
    expect(dead_code, reason = "Linux reads every entry through statx")
)]
fn device_number(raw: &Stat) -> u64 {
    widen(raw.st_dev)
}

fn widen(value: impl Into<u64>) -> u64 {
    value.into()
}

/// The size, widened the way `std` widens it.
///
/// The platform types it signed and never reports a negative one.
#[expect(clippy::cast_sign_loss, reason = "matches how std widens st_size")]
#[cfg_attr(
    target_os = "linux",
    expect(dead_code, reason = "Linux reads every entry through statx")
)]
fn file_size(raw: &Stat) -> u64 {
    raw.st_size as u64
}

fn narrow(value: impl Into<u32>) -> u32 {
    value.into()
}

/// The bits in the width the platform takes them.
///
/// Darwin types the mode narrower than Linux does, so one arm converts and the
/// other casts, the same split [`device_number`] makes for the device.
#[cfg(target_vendor = "apple")]
fn mode_bits(permissions: FilePermissions) -> Mode {
    Mode::from_bits_truncate(permissions.mode() as RawMode)
}

#[cfg(not(target_vendor = "apple"))]
fn mode_bits(permissions: FilePermissions) -> Mode {
    Mode::from_bits_truncate(RawMode::from(permissions.mode()))
}

fn translate(path: &Path, error: Errno) -> FsError {
    match error {
        Errno::NOENT => FsError::NotFound(path.to_path_buf()),
        Errno::ACCESS | Errno::PERM => FsError::PermissionDenied(path.to_path_buf()),
        Errno::NOTDIR | Errno::ISDIR => FsError::WrongKind(path.to_path_buf()),
        Errno::EXIST => FsError::AlreadyExists(path.to_path_buf()),
        Errno::NOTEMPTY => FsError::NotEmpty(path.to_path_buf()),
        other => FsError::Other {
            path: path.to_path_buf(),
            message: other.to_string(),
        },
    }
}

#[cfg(test)]
#[path = "directory_children_bounds_tests.rs"]
mod children_bounds_tests;

#[cfg(test)]
mod tests;
