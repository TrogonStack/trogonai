//! The files the runtime keeps for one person, and the rules for writing them.

#[cfg(any(test, feature = "memory"))]
pub mod counting;
#[cfg(any(test, feature = "memory"))]
pub mod memory;

use std::any::Any;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Timer};
use crate::current_process::UserId;

/// A name that was not usable as a single entry in a directory.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` does not name a single entry in a directory")]
pub struct UnsafeLeafNameError(pub String);

/// The name of one entry inside a directory, and nothing more.
///
/// A type carries the check to every one of them at once, including the ones that are written
/// later.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LeafName(Cow<'static, str>);

impl LeafName {
    /// The name, if it names an entry rather than a path or a place in the tree.
    ///
    /// # Errors
    ///
    /// Returns [`UnsafeLeafNameError`] for an empty name, for `.` or `..`, and for
    /// anything containing a separator in either slash direction. Windows
    /// separators are refused on every platform, because the name may have come
    /// from a file written on another one.
    pub fn new(name: impl Into<String>) -> Result<Self, UnsafeLeafNameError> {
        let name = name.into();
        if !is_leaf(name.as_bytes()) {
            return Err(UnsafeLeafNameError(name));
        }
        Ok(Self(Cow::Owned(name)))
    }

    /// A name fixed in the source, checked when the program is compiled.
    ///
    /// # Panics
    ///
    /// When `name` would be refused by [`Self::new`]; in a `const` this stops
    /// the build instead.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Self {
        assert!(is_leaf(name.as_bytes()), "a fixed leaf name must name a single entry");
        Self(Cow::Borrowed(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `name` is nonempty, is not `.` or `..`, and holds no separator in
/// either slash direction.
const fn is_leaf(name: &[u8]) -> bool {
    if matches!(name, b"" | b"." | b"..") {
        return false;
    }
    let mut index = 0;
    while index < name.len() {
        if name[index] == b'/' || name[index] == b'\\' {
            return false;
        }
        index += 1;
    }
    true
}

impl std::fmt::Display for LeafName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Permission bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mode(u32);

impl Mode {
    /// Readable and writable by its owner and by nobody else.
    pub const PRIVATE_FILE: Self = Self(0o600);
    /// Enterable and listable by its owner and by nobody else.
    pub const PRIVATE_DIR: Self = Self(0o700);

    /// The permission bits, with anything above them discarded.
    #[must_use]
    pub const fn new(bits: u32) -> Self {
        Self(bits & 0o777)
    }

    /// The permission bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether anyone at all may write.
    #[must_use]
    pub const fn is_writable(self) -> bool {
        self.0 & 0o222 != 0
    }

    /// Whether anyone other than the owner may write.
    ///
    /// Private state is refused on these terms even when the runtime is only reading it:
    /// a file somebody else can rewrite is a file whose contents the runtime cannot
    /// attribute to itself, and a reader that trusted it would act on what that
    /// somebody wrote.
    #[must_use]
    pub const fn is_writable_by_group_or_other(self) -> bool {
        self.0 & 0o022 != 0
    }
}

impl std::fmt::Display for Mode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "0o{:03o}", self.0)
    }
}

/// What kind of thing an entry is, as far as private state cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A Unix domain socket, bound and listening or otherwise.
    Socket,
    /// A symlink, a device, or anything else private state refuses to touch.
    Other,
}

/// What the host knows about an entry, without following a link to reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    /// What the entry is.
    pub kind: FileKind,
    /// How many names refer to this file.
    pub links: u64,
    /// Permission bits.
    pub mode: Mode,
    /// How many bytes it holds, for an entry that holds bytes at all.
    ///
    /// A caller that has to add up what a directory is holding would otherwise
    /// have to read every file in it to find out.
    pub size: u64,
    /// Which entry this is, as the host counts entries.
    ///
    /// Two names for the same entry answer with the same number, and a file
    /// that was replaced rather than written into answers with a different one.
    /// That is what lets a reader that measured a file, went away, and came
    /// back tell "nothing happened" from "somebody rewrote this", without
    /// reading either version.
    ///
    /// Hosts that have no such notion answer `0` for everything, which reads as
    /// "these may or may not be the same entry" rather than as "they are".
    pub inode: u64,
    /// Which store the entry lives in, as the host counts stores.
    ///
    /// An entry is only named by its number within one of these, so two entries
    /// with the same [`Stat::inode`] on different devices are different entries.
    /// A reader that keeps a note of what it measured has to keep both, or a
    /// session directory that moved between disks reads as the one it replaced.
    ///
    /// Hosts that have no such notion answer `0`, the same way they do for
    /// [`Stat::inode`].
    pub device: u64,
    /// When what the entry holds last changed, in nanoseconds either side of
    /// the epoch.
    ///
    /// Signed, because an entry may carry a moment before the epoch, and a host
    /// that reported one as an enormous positive number would make it the
    /// newest thing on disk.
    pub modified_ns: i128,
    /// When what is known about the entry last changed, in nanoseconds either
    /// side of the epoch.
    ///
    /// Later than [`Stat::modified_ns`] when the contents stayed put and
    /// something else did not: a rename into place, a permission change, a
    /// second name appearing. A reader checking whether a file is still the one
    /// it measured wants both, because either moving is enough to mean no.
    pub changed_ns: i128,
    /// Who owns the entry, where the host has a notion of ownership.
    ///
    /// `None` on a host that has none, which is never treated as "owned by
    /// nobody": a caller comparing this against an expected owner has to treat
    /// the absence of an answer as its own case, not as a match or a mismatch.
    pub owner: Option<UserId>,
}

impl Stat {
    /// Whether this is a regular file reachable under exactly one name.
    ///
    /// A second link is another name for the same bytes, held by someone who may
    /// not be the owner of this one, so a file with two of them is not private
    /// state whatever its permissions say.
    #[must_use]
    pub const fn is_lone_file(self) -> bool {
        matches!(self.kind, FileKind::File) && self.links == 1
    }

    /// Whether this is a lone regular file that only its owner can read.
    #[must_use]
    pub const fn is_private_file(self) -> bool {
        self.is_lone_file() && self.mode.bits() == Mode::PRIVATE_FILE.bits()
    }

    /// Whether this is a directory that only its owner can enter.
    #[must_use]
    pub const fn is_private_dir(self) -> bool {
        matches!(self.kind, FileKind::Directory) && self.mode.bits() == Mode::PRIVATE_DIR.bits()
    }
}

/// Something the host could not do.
///
/// The variants are the ones the rules below distinguish. Everything else is
/// [`Self::Other`], which always means the operation failed and never means
/// anything about the path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostFailureError {
    /// Nothing is there.
    #[error("no such entry")]
    NotFound,
    /// Something is there already.
    #[error("already exists")]
    AlreadyExists,
    /// A path component is a symlink, or a chain of them.
    #[error("a symlink is in the way")]
    Symlink,
    /// A directory was required and something else was found, or the reverse.
    #[error("wrong kind of entry")]
    WrongKind,
    /// The host refused.
    #[error("permission denied")]
    PermissionDenied,
    /// This host cannot lock files at all.
    #[error("file locks are not supported here")]
    LocksUnsupported,
    /// This host cannot set permissions, or cannot set these.
    #[error("permissions cannot be set here")]
    PermissionsUnsupported,
    /// More was there than the caller allowed itself to read.
    ///
    /// A file that does not fit the limit it was read under is not a value with
    /// its tail cut off. It is not the file the runtime wrote, so the size is reported
    /// rather than the prefix.
    #[error("the entry is larger than the limit for reading it")]
    TooLarge,
    /// A directory still holds names, so removing it would remove them too.
    ///
    /// Removing a directory removes only the empty one; a caller that means to
    /// take everything under it with it asks for that in so many words with
    /// [`PrivateDirHandle::remove_child_tree`].
    #[error("the directory still holds entries")]
    NotEmpty,
    /// Anything else the host reports.
    #[error("{0}")]
    Other(String),
}

impl HostFailureError {
    /// One word for a trace line, where a sentence would break the shape.
    ///
    /// Private state is traced as `step=... err=...`, so what goes after `err=` has to be a
    /// token.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::NotFound => "NotFound",
            Self::AlreadyExists => "AlreadyExists",
            Self::Symlink => "Symlink",
            Self::WrongKind => "WrongKind",
            Self::PermissionDenied => "PermissionDenied",
            Self::LocksUnsupported => "LocksUnsupported",
            Self::PermissionsUnsupported => "PermissionsUnsupported",
            Self::TooLarge => "TooLarge",
            Self::NotEmpty => "NotEmpty",
            Self::Other(_) => "HostFailed",
        }
    }
}

/// Whether an entry was found or made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened<T> {
    /// It was already there.
    Existing(T),
    /// It was created by this call.
    Created(T),
}

impl<T> Opened<T> {
    /// The handle, however it was obtained.
    pub fn into_handle(self) -> T {
        match self {
            Self::Existing(handle) | Self::Created(handle) => handle,
        }
    }

    /// Whether this call is what made it.
    ///
    /// A new entry is not on disk until its parent directory is synced, so the
    /// caller that made one owes that sync and the caller that found one does
    /// not.
    pub const fn was_created(&self) -> bool {
        matches!(self, Self::Created(_))
    }
}

/// An open directory that names are resolved inside.
///
/// Every method takes a single [`LeafName`] and resolves it inside this
/// directory without following symlinks and without leaving it. That is the
/// whole reason the handle exists rather than a path: a path is re-resolved on
/// every call and can mean something different each time.
#[async_trait]
pub trait PrivateDirHandle: Send + Sync + Any {
    /// The handle this one forwards to, when it wraps another.
    ///
    /// A host renames only between its own directories, so a wrapper that
    /// leaves this at `None` cannot be moved into from an unwrapped handle.
    fn wrapped_dir(&self) -> Option<&dyn PrivateDirHandle> {
        None
    }

    /// Describes this directory.
    async fn stat(&self) -> Result<Stat, HostFailureError>;

    /// Describes a child, without following a link to reach it.
    ///
    /// `None` means nothing is there. A link to something that does not exist is
    /// something being there.
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError>;

    /// Sets this directory's permissions.
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError>;

    /// Flushes this directory's own contents, meaning the names in it.
    ///
    /// Renaming a file is durable only once the directory holding the name has
    /// been synced, which is why this exists separately from syncing a file.
    async fn sync(&self) -> Result<(), HostFailureError>;

    /// Opens a child directory, creating it with `mode` if it is not there.
    ///
    /// Fails with [`HostFailureError::Symlink`] or [`HostFailureError::WrongKind`] rather
    /// than following or replacing whatever is in the way.
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError>;

    /// Opens a child file, creating it with `mode` if it is not there.
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError>;

    /// The names of everything in this directory.
    ///
    /// `.` and `..` are not among them, and neither is any name that does not
    /// name a single entry: a directory the runtime keeps state in can be written to by
    /// anything with the permissions, and one unusable name should not hide
    /// every usable one beside it. The order is whatever the host gives, so a
    /// caller that needs one sorts.
    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError>;

    /// Opens a child directory that is already there, creating nothing.
    ///
    /// `None` means nothing is there, which is what a reader of private state
    /// asks: somebody who has never stored anything has no directory, and making
    /// one to discover that would write on a read.
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError>;

    /// Opens a child file that is already there, creating nothing.
    ///
    /// Opened for reading only, so a file its owner has made unwritable still
    /// reads. `None` means nothing is there; a symlink is something being there
    /// and fails with [`HostFailureError::Symlink`] rather than being followed.
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError>;

    /// Opens a child file that is already there for writing, creating nothing.
    ///
    /// The same open as [`Self::open_child_file`] except that what comes back
    /// can be written through. A writer that appends to a file somebody else is
    /// also appending to has to open the one that is there rather than the one
    /// it would have made, so a missing file is `None` and never a new empty
    /// one.
    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError>;

    /// Opens a child file that is already there for reading, following a link
    /// to reach it.
    ///
    /// Every other open here refuses a link, because a name that sends a read
    /// or a write somewhere else is how private state is taken or planted. A
    /// person who put the link there themselves is the exception: the link is
    /// theirs, and reaching through it is the only way to leave it standing.
    /// So this is asked for by name, per file, by the one caller that has
    /// decided that file may be linked, and nothing else follows anything.
    ///
    /// What is opened is the target, so [`PrivateFileHandle::stat`] describes
    /// the file the link reaches and the caller's checks land on it. `None`
    /// means the name is free, or the link is there and points at nothing.
    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError>;

    /// Opens a child file that is already there for writing, following a link
    /// to reach it.
    ///
    /// [`Self::open_linked_child_file`] and [`Self::open_existing_child_file`]
    /// in one: what the link reaches is written, and the link itself is left
    /// standing rather than replaced by the file that was written.
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError>;

    /// Creates a file nothing else can be holding, to be renamed over `base`.
    ///
    /// The host mints the name because only the host can create it and be sure it was not
    /// already there: the file must be created exclusively, with `mode`, and under a name that
    /// cannot be guessed. The name is returned so the caller can rename it or clean it up.
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError>;

    /// Renames a child over another name in this same directory.
    ///
    /// Replacing an existing name is atomic: a reader sees the old file or the
    /// new one.
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError>;

    /// Renames a child over another name in this same directory, refusing if
    /// `to` is already there.
    ///
    /// [`Self::rename_child`] with the one thing publishing something staged
    /// under a name nobody else could have taken needs: a `to` that exists
    /// already means somebody else got there first, and [`HostFailureError::AlreadyExists`]
    /// says so rather than silently taking their place.
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError>;

    /// Moves a child into `into`, over whatever name is already there.
    ///
    /// The same atomic replacement [`Self::rename_child`] performs, for the one
    /// thing it cannot do: a directory staged somewhere private and moved into
    /// place once it is whole is how a recovered session is written, and the two
    /// names are in two directories.
    ///
    /// Both directories have to belong to the same host, because a name cannot
    /// be moved between filesystems. A host looks through any wrappers around
    /// `into`, and one handed a directory that is not its own reports
    /// [`HostFailureError::Other`] rather than copying.
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError>;

    /// Removes a child.
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError>;

    /// Removes a child and everything under it.
    ///
    /// A name that is not there was already removed, so nothing is reported for
    /// it. Anything that is not a directory is unlinked, symlinks included and
    /// never followed, because what is being removed is a name rather than what
    /// the name reaches.
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailureError> {
        let Some(stat) = self.stat_child(name).await? else {
            return Ok(());
        };
        if stat.kind == FileKind::Directory
            && let Some(child) = self.open_child_dir(name).await?
        {
            for entry in child.children().await? {
                child.remove_child_tree(&entry).await?;
            }
        }
        match self.remove_child(name).await {
            Ok(()) | Err(HostFailureError::NotFound) => Ok(()),
            Err(failure) => Err(failure),
        }
    }
}

impl dyn PrivateDirHandle {
    /// The host's own handle under every wrapper around this one.
    #[must_use]
    pub fn host_dir(&self) -> &dyn PrivateDirHandle {
        let mut dir = self;
        while let Some(inner) = dir.wrapped_dir() {
            dir = inner;
        }
        dir
    }
}

/// An open file in a private directory.
#[async_trait]
pub trait PrivateFileHandle: Send + Sync {
    /// Describes the open file itself, not the name it was opened by.
    async fn stat(&self) -> Result<Stat, HostFailureError>;

    /// Sets this file's permissions.
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError>;

    /// Reads the whole file, as long as the whole of it fits `limit`.
    ///
    /// Fails with [`HostFailureError::TooLarge`] rather than returning a prefix. A
    /// caller reading private state is reading something it wrote, so a file
    /// that no longer fits is a file it did not write.
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError>;

    /// Reads a window of the file, starting at `offset`.
    ///
    /// Unlike [`PrivateFileHandle::read_all`], a short answer is not a refusal:
    /// it means the file ended inside the window, and an offset past the end is
    /// an empty answer rather than an error, because a caller walking a file to
    /// its end learns it has arrived the same way either time. A caller that
    /// walks a large file in overlapping windows cannot hold the whole of it,
    /// so refusing to return a prefix would leave it nothing to do.
    ///
    /// Provided so a host only has to implement the unbounded read, at the cost
    /// of pulling the whole prefix into memory on that host. A host that can
    /// seek should override it, because that is the point of asking.
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        let whole = self.read_all(usize::MAX).await?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(whole.len());
        let end = start.saturating_add(len).min(whole.len());
        Ok(whole[start..end].to_vec())
    }

    /// Replaces the file's contents.
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError>;

    /// Writes into the file at `offset`, leaving the rest of it alone.
    ///
    /// This is what an append-only file that several processes share is written
    /// with: each writer holds the lock, reads where the records end, and puts
    /// its own after that, so nobody's record is lost to somebody else having
    /// rewritten the whole file in between. Writing past the end grows the file
    /// to reach the offset.
    ///
    /// Required rather than provided, because the obvious fallback is to read
    /// the file, splice, and write the whole of it back, which is precisely the
    /// rewrite a caller asking for this is trying not to do.
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError>;

    /// Cuts the file back to `length`, throwing away whatever followed it.
    ///
    /// The other half of [`PrivateFileHandle::write_at`]: a writer that finds a
    /// fragment left behind by a process that died mid-record has to take the
    /// fragment off before adding its own, and the file it is repairing is the
    /// one it already holds open under the lock, so replacing the name with a
    /// fresh file would hand it a handle to something nobody else is looking
    /// at.
    ///
    /// Growing is not what this is for; a length past the end is left to the
    /// host, which is asked only to cut.
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError>;

    /// Flushes the file's contents to storage.
    async fn sync(&self) -> Result<(), HostFailureError>;

    /// Takes the file's advisory lock if it is free.
    ///
    /// `Ok(false)` means somebody else holds it. Fails with
    /// [`HostFailureError::LocksUnsupported`] where the platform has no such thing,
    /// which is never reported as an acquired lock.
    async fn try_lock(&self) -> Result<bool, HostFailureError>;

    /// Releases the lock this handle holds.
    ///
    /// Not async and not fallible, because it is what dropping a lock does and a
    /// drop can neither wait nor report. A host that releases the lock when the
    /// handle closes may leave this empty.
    fn unlock(&self);
}

/// Why private state could not be written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DurableError {
    /// The path is not what it has to be for the write to be safe.
    ///
    /// A symlink, a directory, a file with more than one name: something that
    /// would send the write somewhere other than where it was meant to go.
    #[error("the target is not a private file trogonai can safely replace")]
    PathUnsafe,
    /// The host cannot give private state the permissions it requires.
    #[error("this host cannot restrict the file to its owner")]
    PermissionsUnsupported,
    /// The existing file cannot be written by anyone.
    #[error("the existing file is not writable")]
    AccessDenied,
    /// Nothing was written and the old contents are still there.
    #[error("the file was not replaced: {0}")]
    NotWritten(HostFailureError),
    /// The new contents are in place but may not survive a crash.
    ///
    /// The rename succeeded, so a reader sees the new file; what failed is the
    /// confirmation that it is on storage. Callers that must know report this
    /// rather than success, because retrying is safe and assuming is not.
    #[error("the file was replaced but may not have reached storage: {0}")]
    Indeterminate(HostFailureError),
    /// The host failed in a way that says nothing about the path.
    #[error("{0}")]
    Host(HostFailureError),
}

impl DurableError {
    /// One word for a trace line, as [`HostFailureError::name`] is for the host.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::PathUnsafe => "PathUnsafe",
            Self::PermissionsUnsupported => "PermissionsUnsupported",
            Self::AccessDenied => "AccessDenied",
            Self::NotWritten(_) => "NotWritten",
            Self::Indeterminate(_) => "Indeterminate",
            Self::Host(failure) => failure.name(),
        }
    }
}

/// Why a lock could not be taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockError {
    /// Somebody else still held it when the wait ran out.
    #[error("another process holds the lock")]
    Busy,
    /// The caller asked to stop waiting.
    #[error("cancelled while waiting for the lock")]
    Cancelled,
    /// This host has no advisory locks.
    ///
    /// Never silently treated as an acquired lock: the caller asked to be alone
    /// with the file, and here nothing can promise that.
    #[error("this host cannot lock files")]
    Unsupported,
    /// The lock file itself could not be opened.
    #[error("{0}")]
    Unavailable(#[from] DurableError),
}

mod constants;
use constants::LOCK_RETRY_INTERVAL;

/// A held advisory lock.
///
/// Dropping it releases the lock, so a caller cannot return early and leave the file locked.
pub struct PrivateFileLock {
    file: Box<dyn PrivateFileHandle>,
}

impl PrivateFileLock {
    /// Releases the lock now rather than at the end of the scope.
    pub fn release(self) {
        drop(self);
    }
}

impl Drop for PrivateFileLock {
    fn drop(&mut self) {
        self.file.unlock();
    }
}

impl std::fmt::Debug for PrivateFileLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateFileLock")
    }
}

/// A directory holding one person's private state.
///
/// The directory handed in is the caller's to vouch for, exactly as it is there; directories
/// reached through [`Self::child`] are made private and confirmed private before they are
/// returned.
#[derive(Clone)]
pub struct PrivateStore {
    dir: Arc<dyn PrivateDirHandle>,
    profile: Option<(trogonai_harness_types::Profile, LeafName)>,
}

impl PrivateStore {
    /// The store rooted at an open directory.
    #[must_use]
    pub fn new(dir: Arc<dyn PrivateDirHandle>) -> Self {
        Self { dir, profile: None }
    }

    /// Selects a profile leaf within this already-open parent capability.
    ///
    /// # Errors
    /// Returns an error if the explicit root does not name an absolute directory leaf.
    pub fn with_profile(mut self, profile: &trogonai_harness_types::Profile) -> Result<Self, DurableError> {
        if !profile.root().is_absolute() && !profile.root().to_str().is_some_and(|root| root.starts_with('/')) {
            return Err(DurableError::PathUnsafe);
        }
        if profile.root().to_str().is_none_or(|root| {
            root.chars().any(char::is_control) || root.split(['/', '\\']).any(|part| part == "." || part == "..")
        }) {
            return Err(DurableError::PathUnsafe);
        }
        let name = profile
            .root()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(DurableError::PathUnsafe)?;
        let leaf = LeafName::new(name).map_err(|_| DurableError::PathUnsafe)?;
        self.profile = Some((profile.clone(), leaf));
        Ok(self)
    }

    /// The selected root, when this handle was explicitly composed as its parent.
    #[must_use]
    pub fn profile(&self) -> Option<&trogonai_harness_types::Profile> {
        self.profile.as_ref().map(|(profile, _)| profile)
    }

    /// The profile leaf beneath this parent, with the historical default retained.
    #[must_use]
    pub fn profile_directory(&self) -> LeafName {
        const DEFAULT: LeafName = LeafName::from_static(trogonai_harness_types::Profile::DIR_NAME);
        self.profile.as_ref().map_or(DEFAULT, |(_, leaf)| leaf.clone())
    }

    /// The directory itself, for callers that need to reach past these rules.
    #[must_use]
    pub fn handle(&self) -> &Arc<dyn PrivateDirHandle> {
        &self.dir
    }

    /// A store in a subdirectory, created private if it is not there yet.
    ///
    /// An existing directory is forced to `0700` and then confirmed, so a
    /// directory that was made world-readable by something else is closed rather
    /// than trusted.
    ///
    /// # Errors
    ///
    /// [`DurableError::PathUnsafe`] when a symlink or a non-directory holds the
    /// name, [`DurableError::PermissionsUnsupported`] when the host cannot make
    /// it private.
    pub async fn child(&self, name: &LeafName) -> Result<Self, DurableError> {
        let opened = self
            .dir
            .open_or_create_child_dir(name, Mode::PRIVATE_DIR)
            .await
            .map_err(|failure| match failure {
                HostFailureError::Symlink | HostFailureError::WrongKind => DurableError::PathUnsafe,
                other => DurableError::Host(other),
            })?;
        let created = opened.was_created();
        let dir = opened.into_handle();

        dir.set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| DurableError::PermissionsUnsupported)?;
        let stat = dir.stat().await.map_err(DurableError::Host)?;
        if !matches!(stat.kind, FileKind::Directory) {
            return Err(DurableError::PathUnsafe);
        }
        if !stat.is_private_dir() {
            return Err(DurableError::PermissionsUnsupported);
        }

        if created {
            self.dir.sync().await.map_err(DurableError::Host)?;
        }
        Ok(Self::new(dir))
    }

    /// A store in a subdirectory that is already there, creating nothing.
    ///
    /// The counterpart of [`Self::child`] for a reader that must not bring
    /// private state into being: making the directory in order to discover it
    /// was never there would write on a read. What is there is forced to `0700`
    /// and confirmed exactly as [`Self::child`] does, so a directory something
    /// else made group-readable is closed rather than trusted.
    ///
    /// # Errors
    ///
    /// As [`Self::child`], plus [`DurableError::PermissionsUnsupported`] for a
    /// directory its owner has made unwritable, which cannot be made private
    /// and must not be written to as it is.
    pub async fn existing_child(&self, name: &LeafName) -> Result<Option<Self>, DurableError> {
        let Some(dir) = self.dir.open_child_dir(name).await.map_err(|failure| match failure {
            HostFailureError::Symlink | HostFailureError::WrongKind => DurableError::PathUnsafe,
            other => DurableError::Host(other),
        })?
        else {
            return Ok(None);
        };
        Self::harden(dir).await.map(Some)
    }

    /// Forces an open directory private, and confirms it stayed that way.
    async fn harden(dir: Arc<dyn PrivateDirHandle>) -> Result<Self, DurableError> {
        let found = dir.stat().await.map_err(DurableError::Host)?;
        if !matches!(found.kind, FileKind::Directory) {
            return Err(DurableError::PathUnsafe);
        }
        if !found.mode.is_writable() {
            return Err(DurableError::PermissionsUnsupported);
        }

        dir.set_permissions(Mode::PRIVATE_DIR)
            .await
            .map_err(|_| DurableError::PermissionsUnsupported)?;

        let confirmed = dir.stat().await.map_err(DurableError::Host)?;
        if !matches!(confirmed.kind, FileKind::Directory) {
            return Err(DurableError::PathUnsafe);
        }
        if !confirmed.is_private_dir() {
            return Err(DurableError::PermissionsUnsupported);
        }
        Ok(Self::new(dir))
    }

    /// Replaces a private file's contents, all of them or none of them.
    ///
    /// The new contents are written to a file nothing else holds, confirmed to
    /// be private, flushed, and only then renamed over the old name. A failure
    /// before the rename leaves the old contents exactly as they were.
    ///
    /// # Errors
    ///
    /// [`DurableError::NotWritten`] says the old contents are still there.
    /// [`DurableError::Indeterminate`] says the new contents are in place but
    /// have not been confirmed to have reached storage.
    pub async fn replace(&self, name: &LeafName, bytes: &[u8]) -> Result<(), DurableError> {
        self.replace_unsynced(name, bytes).await?;
        self.sync().await
    }

    /// Puts the new contents under the name without making the name durable.
    ///
    /// [`Self::replace`] is this followed by [`Self::sync`]. They are apart so a
    /// caller that has something to do in between them can: a run that records
    /// where it stands has one recovery to answer for if it stops after the
    /// rename and another if it stops after the sync, and the two are only
    /// separate moments if something can be put between them.
    ///
    /// # Errors
    ///
    /// See [`Self::replace`].
    pub async fn replace_unsynced(&self, name: &LeafName, bytes: &[u8]) -> Result<(), DurableError> {
        self.check_replaceable(name).await?;

        let (temp_name, mut temp) = self
            .dir
            .create_temp_child(name, Mode::PRIVATE_FILE)
            .await
            .map_err(DurableError::NotWritten)?;

        match Self::fill(temp.as_mut(), bytes).await {
            Ok(()) => {}
            Err(error) => {
                drop(temp);
                self.discard_temp(&temp_name).await;
                return Err(error);
            }
        }
        drop(temp);

        if let Err(failure) = self.dir.rename_child(&temp_name, name).await {
            self.discard_temp(&temp_name).await;
            return Err(DurableError::NotWritten(failure));
        }

        let stat = self
            .dir
            .stat_child(name)
            .await
            .map_err(DurableError::Indeterminate)?
            .ok_or(DurableError::Indeterminate(HostFailureError::NotFound))?;
        if !stat.is_private_file() {
            return Err(DurableError::Indeterminate(HostFailureError::WrongKind));
        }
        Ok(())
    }

    /// Puts the new contents into whatever the name links to.
    ///
    /// [`Self::replace`] publishes by renaming a temporary file over the name,
    /// which is atomic and which would leave a regular file where a link used
    /// to be. A caller that has found a link and means to keep it cannot
    /// publish that way, so the target is written in place instead. That trade
    /// is real: a write interrupted here leaves a half-written file where a
    /// rename would have left the old one whole. Only a caller that takes the
    /// lock and keeps a copy of what it is replacing should make it.
    ///
    /// # Errors
    ///
    /// [`DurableError::PathUnsafe`] when the link reaches something other than
    /// a file of its own, [`DurableError::AccessDenied`] when that file cannot
    /// be written, [`DurableError::NotWritten`] when the link reaches nothing.
    pub async fn write_through_link(&self, name: &LeafName, bytes: &[u8]) -> Result<(), DurableError> {
        let mut file = self
            .dir
            .open_existing_linked_child_file(name)
            .await
            .map_err(DurableError::NotWritten)?
            .ok_or(DurableError::NotWritten(HostFailureError::NotFound))?;

        let stat = file.stat().await.map_err(DurableError::NotWritten)?;
        if !stat.is_lone_file() {
            return Err(DurableError::PathUnsafe);
        }
        if !stat.mode.is_writable() {
            return Err(DurableError::AccessDenied);
        }

        file.write_all(bytes).await.map_err(DurableError::NotWritten)?;
        file.sync().await.map_err(DurableError::Indeterminate)
    }

    /// Makes the names this directory holds outlast the process.
    ///
    /// # Errors
    ///
    /// [`DurableError::Indeterminate`], because a directory whose sync failed is
    /// one whose new names may or may not have reached storage.
    pub async fn sync(&self) -> Result<(), DurableError> {
        self.dir.sync().await.map_err(DurableError::Indeterminate)
    }

    /// Takes a private file's advisory lock, waiting up to `within` for it.
    ///
    /// The lock file is created private if it is not there. Waiting is a poll,
    /// so `cancel` is noticed between attempts rather than only at the end.
    ///
    /// The deadline is measured on [`Clock::elapsed`], which only moves forward.
    ///
    /// # Errors
    ///
    /// [`LockError::Busy`] when the wait ran out, [`LockError::Cancelled`] when
    /// the caller asked to stop, [`LockError::Unsupported`] where the host has
    /// no advisory locks at all.
    pub async fn lock(
        &self,
        name: &LeafName,
        within: Duration,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, LockError> {
        let file = self.open_lock_file(name).await?;
        Self::wait_for(file, within, clock, timer, cancel).await
    }

    /// Takes the lock only if the lock file is already there.
    ///
    /// A reader that must not bring private state into being uses this: creating
    /// the lock file would create the very directory contents it is checking for,
    /// and a report about what a person has spent should not be what first writes
    /// to their profile.
    ///
    /// # Errors
    ///
    /// The same as [`PrivateStore::lock`].
    pub async fn lock_existing(
        &self,
        name: &LeafName,
        within: Duration,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<Option<PrivateFileLock>, LockError> {
        let Some(file) = self.open_existing_lock_file(name).await? else {
            return Ok(None);
        };
        Self::wait_for(file, within, clock, timer, cancel).await.map(Some)
    }

    /// Polls for the lock until it is taken, the wait runs out, or the caller
    /// stops asking.
    async fn wait_for(
        file: Box<dyn PrivateFileHandle>,
        within: Duration,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, LockError> {
        let started = clock.elapsed();
        let interval = LOCK_RETRY_INTERVAL.min(within);

        loop {
            if cancel.is_cancelled() {
                return Err(LockError::Cancelled);
            }
            match file.try_lock().await {
                Ok(true) => return Ok(PrivateFileLock { file }),
                Ok(false) => {}
                Err(HostFailureError::LocksUnsupported) => return Err(LockError::Unsupported),
                Err(failure) => return Err(DurableError::Host(failure).into()),
            }
            if clock.elapsed().saturating_sub(started) >= within {
                return Err(LockError::Busy);
            }
            timer.sleep(interval).await;
        }
    }

    /// Refuses a replacement that would write through something it should not.
    /// Checks mutation safety without creating or changing any entry.
    ///
    /// A missing target is permitted. Links, non-files and unwritable files
    /// are refused. Replacement rechecks this condition before publication.
    ///
    /// # Errors
    ///
    /// Returns [`DurableError::PathUnsafe`] for links or non-files,
    /// [`DurableError::AccessDenied`] for unwritable files, and
    /// [`DurableError::NotWritten`] for a failed host inspection.
    pub async fn check_replaceable(&self, name: &LeafName) -> Result<(), DurableError> {
        let existing = match self.dir.stat_child(name).await {
            Ok(Some(stat)) => stat,
            Ok(None) => return Ok(()),
            Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                return Err(DurableError::PathUnsafe);
            }
            Err(failure) => return Err(DurableError::NotWritten(failure)),
        };
        if !existing.is_lone_file() {
            return Err(DurableError::PathUnsafe);
        }
        if !existing.mode.is_writable() {
            return Err(DurableError::AccessDenied);
        }
        Ok(())
    }

    /// Writes the new contents into the temporary file and flushes them.
    async fn fill(temp: &mut dyn PrivateFileHandle, bytes: &[u8]) -> Result<(), DurableError> {
        temp.set_permissions(Mode::PRIVATE_FILE)
            .await
            .map_err(|_| DurableError::PermissionsUnsupported)?;

        let stat = temp.stat().await.map_err(DurableError::NotWritten)?;
        if !stat.is_lone_file() {
            return Err(DurableError::PathUnsafe);
        }
        if stat.mode.bits() != Mode::PRIVATE_FILE.bits() {
            return Err(DurableError::PermissionsUnsupported);
        }

        temp.write_all(bytes).await.map_err(DurableError::NotWritten)?;
        temp.sync().await.map_err(DurableError::NotWritten)
    }

    /// Opens the lock file, and says so plainly when there is not one.
    ///
    /// The same three conditions as [`PrivateStore::open_lock_file`] apply to
    /// what is there: a lone regular file nobody else may read, because a lock
    /// held on something anybody could have put there locks nothing.
    async fn open_existing_lock_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, DurableError> {
        let file = match self.dir.open_child_file(name).await {
            Ok(Some(file)) => file,
            Ok(None) | Err(HostFailureError::NotFound) => return Ok(None),
            Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                return Err(DurableError::PathUnsafe);
            }
            Err(failure) => return Err(DurableError::Host(failure)),
        };
        let stat = file.stat().await.map_err(DurableError::Host)?;
        if !stat.is_lone_file() {
            return Err(DurableError::PathUnsafe);
        }
        if stat.mode.bits() != Mode::PRIVATE_FILE.bits() {
            return Err(DurableError::PermissionsUnsupported);
        }
        Ok(Some(file))
    }

    /// Removes a temporary file, if it is still the one that was created.
    async fn discard_temp(&self, name: &LeafName) {
        match self.dir.stat_child(name).await {
            Ok(Some(stat)) if stat.is_lone_file() => {}
            _ => return,
        }
        let _ = self.dir.remove_child(name).await;
    }

    /// Opens the lock file, creating it private if it is not there.
    async fn open_lock_file(&self, name: &LeafName) -> Result<Box<dyn PrivateFileHandle>, DurableError> {
        let opened = self
            .dir
            .open_or_create_child_file(name, Mode::PRIVATE_FILE)
            .await
            .map_err(|failure| match failure {
                HostFailureError::Symlink | HostFailureError::WrongKind => DurableError::PathUnsafe,
                other => DurableError::Host(other),
            })?;
        let created = opened.was_created();
        let file = opened.into_handle();

        if created {
            file.set_permissions(Mode::PRIVATE_FILE)
                .await
                .map_err(|_| DurableError::PermissionsUnsupported)?;
            self.dir.sync().await.map_err(DurableError::Host)?;
        }

        let stat = file.stat().await.map_err(DurableError::Host)?;
        if !stat.is_lone_file() {
            return Err(DurableError::PathUnsafe);
        }
        if stat.mode.bits() != Mode::PRIVATE_FILE.bits() {
            return Err(DurableError::PermissionsUnsupported);
        }
        Ok(file)
    }
}

impl std::fmt::Debug for PrivateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateStore")
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod selected_profile_tests;
