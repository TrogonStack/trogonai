//! The files the runtime keeps for one person, and the rules for writing them.

#[cfg(any(test, feature = "memory"))]
pub mod counting;
#[cfg(any(test, feature = "memory"))]
pub mod memory;

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use crate::cancel::CancelToken;
use crate::clock::{Clock, Timer};
use crate::current_process::UserId;

/// A name that was not usable as a single entry in a directory.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` does not name a single entry in a directory")]
pub struct UnsafeLeafName(pub String);

/// The name of one entry inside a directory, and nothing more.
///
/// A type carries the check to every one of them at once, including the ones that are written
/// later.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LeafName(String);

impl LeafName {
    /// The name, if it names an entry rather than a path or a place in the tree.
    ///
    /// # Errors
    ///
    /// Returns [`UnsafeLeafName`] for an empty name, for `.` or `..`, and for
    /// anything containing a separator in either slash direction. Windows
    /// separators are refused on every platform, because the name may have come
    /// from a file written on another one.
    pub fn new(name: impl Into<String>) -> Result<Self, UnsafeLeafName> {
        let name = name.into();
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(UnsafeLeafName(name));
        }
        Ok(Self(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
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
pub enum HostFailure {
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

impl HostFailure {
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
    /// Describes this directory.
    async fn stat(&self) -> Result<Stat, HostFailure>;

    /// Describes a child, without following a link to reach it.
    ///
    /// `None` means nothing is there. A link to something that does not exist is
    /// something being there.
    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailure>;

    /// Sets this directory's permissions.
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailure>;

    /// Flushes this directory's own contents, meaning the names in it.
    ///
    /// Renaming a file is durable only once the directory holding the name has
    /// been synced, which is why this exists separately from syncing a file.
    async fn sync(&self) -> Result<(), HostFailure>;

    /// Opens a child directory, creating it with `mode` if it is not there.
    ///
    /// Fails with [`HostFailure::Symlink`] or [`HostFailure::WrongKind`] rather
    /// than following or replacing whatever is in the way.
    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailure>;

    /// Opens a child file, creating it with `mode` if it is not there.
    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailure>;

    /// The names of everything in this directory.
    ///
    /// `.` and `..` are not among them, and neither is any name that does not
    /// name a single entry: a directory the runtime keeps state in can be written to by
    /// anything with the permissions, and one unusable name should not hide
    /// every usable one beside it. The order is whatever the host gives, so a
    /// caller that needs one sorts.
    async fn children(&self) -> Result<Vec<LeafName>, HostFailure>;

    /// Opens a child directory that is already there, creating nothing.
    ///
    /// `None` means nothing is there, which is what a reader of private state
    /// asks: somebody who has never stored anything has no directory, and making
    /// one to discover that would write on a read.
    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailure>;

    /// Opens a child file that is already there, creating nothing.
    ///
    /// Opened for reading only, so a file its owner has made unwritable still
    /// reads. `None` means nothing is there; a symlink is something being there
    /// and fails with [`HostFailure::Symlink`] rather than being followed.
    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure>;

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
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure>;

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
    async fn open_linked_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure>;

    /// Opens a child file that is already there for writing, following a link
    /// to reach it.
    ///
    /// [`Self::open_linked_child_file`] and [`Self::open_existing_child_file`]
    /// in one: what the link reaches is written, and the link itself is left
    /// standing rather than replaced by the file that was written.
    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailure>;

    /// Creates a file nothing else can be holding, to be renamed over `base`.
    ///
    /// The host mints the name because only the host can create it and be sure it was not
    /// already there: the file must be created exclusively, with `mode`, and under a name that
    /// cannot be guessed. The name is returned so the caller can rename it or clean it up.
    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailure>;

    /// Renames a child over another name in this same directory.
    ///
    /// Replacing an existing name is atomic: a reader sees the old file or the
    /// new one.
    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailure>;

    /// Renames a child over another name in this same directory, refusing if
    /// `to` is already there.
    ///
    /// [`Self::rename_child`] with the one thing publishing something staged
    /// under a name nobody else could have taken needs: a `to` that exists
    /// already means somebody else got there first, and [`HostFailure::AlreadyExists`]
    /// says so rather than silently taking their place.
    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailure>;

    /// Moves a child into `into`, over whatever name is already there.
    ///
    /// The same atomic replacement [`Self::rename_child`] performs, for the one
    /// thing it cannot do: a directory staged somewhere private and moved into
    /// place once it is whole is how a recovered session is written, and the two
    /// names are in two directories.
    ///
    /// Both directories have to belong to the same host, because a name cannot
    /// be moved between filesystems. A host handed a directory that is not its
    /// own reports [`HostFailure::Other`] rather than copying.
    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailure>;

    /// Removes a child.
    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailure>;

    /// Removes a child and everything under it.
    ///
    /// A name that is not there was already removed, so nothing is reported for
    /// it. Anything that is not a directory is unlinked, symlinks included and
    /// never followed, because what is being removed is a name rather than what
    /// the name reaches.
    async fn remove_child_tree(&self, name: &LeafName) -> Result<(), HostFailure> {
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
            Ok(()) | Err(HostFailure::NotFound) => Ok(()),
            Err(failure) => Err(failure),
        }
    }
}

/// An open file in a private directory.
#[async_trait]
pub trait PrivateFileHandle: Send + Sync {
    /// Describes the open file itself, not the name it was opened by.
    async fn stat(&self) -> Result<Stat, HostFailure>;

    /// Sets this file's permissions.
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailure>;

    /// Reads the whole file, as long as the whole of it fits `limit`.
    ///
    /// Fails with [`HostFailure::TooLarge`] rather than returning a prefix. A
    /// caller reading private state is reading something it wrote, so a file
    /// that no longer fits is a file it did not write.
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailure>;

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
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailure> {
        let whole = self.read_all(usize::MAX).await?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(whole.len());
        let end = start.saturating_add(len).min(whole.len());
        Ok(whole[start..end].to_vec())
    }

    /// Replaces the file's contents.
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailure>;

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
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailure>;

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
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailure>;

    /// Flushes the file's contents to storage.
    async fn sync(&self) -> Result<(), HostFailure>;

    /// Takes the file's advisory lock if it is free.
    ///
    /// `Ok(false)` means somebody else holds it. Fails with
    /// [`HostFailure::LocksUnsupported`] where the platform has no such thing,
    /// which is never reported as an acquired lock.
    async fn try_lock(&self) -> Result<bool, HostFailure>;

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
    NotWritten(HostFailure),
    /// The new contents are in place but may not survive a crash.
    ///
    /// The rename succeeded, so a reader sees the new file; what failed is the
    /// confirmation that it is on storage. Callers that must know report this
    /// rather than success, because retrying is safe and assuming is not.
    #[error("the file was replaced but may not have reached storage: {0}")]
    Indeterminate(HostFailure),
    /// The host failed in a way that says nothing about the path.
    #[error("{0}")]
    Host(HostFailure),
}

impl DurableError {
    /// One word for a trace line, as [`HostFailure::name`] is for the host.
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

/// How long to wait between attempts at a busy lock.
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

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
    profile: Option<trogonai_harness_types::Profile>,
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
        LeafName::new(name).map_err(|_| DurableError::PathUnsafe)?;
        self.profile = Some(profile.clone());
        Ok(self)
    }

    /// The selected root, when this handle was explicitly composed as its parent.
    #[must_use]
    pub fn profile(&self) -> Option<&trogonai_harness_types::Profile> {
        self.profile.as_ref()
    }

    /// The profile leaf beneath this parent, with the historical default retained.
    #[must_use]
    pub fn profile_directory(&self) -> LeafName {
        let name = self
            .profile
            .as_ref()
            .and_then(|profile| profile.root().file_name())
            .and_then(|name| name.to_str())
            .unwrap_or(trogonai_harness_types::Profile::DIR_NAME);
        LeafName::new(name).expect("a composed profile has a validated directory leaf")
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
                HostFailure::Symlink | HostFailure::WrongKind => DurableError::PathUnsafe,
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
            HostFailure::Symlink | HostFailure::WrongKind => DurableError::PathUnsafe,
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
            .ok_or(DurableError::Indeterminate(HostFailure::NotFound))?;
        if !stat.is_private_file() {
            return Err(DurableError::Indeterminate(HostFailure::WrongKind));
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
            .ok_or(DurableError::NotWritten(HostFailure::NotFound))?;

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
                Err(HostFailure::LocksUnsupported) => return Err(LockError::Unsupported),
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
            Err(HostFailure::Symlink | HostFailure::WrongKind) => {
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
            Ok(None) | Err(HostFailure::NotFound) => return Ok(None),
            Err(HostFailure::Symlink | HostFailure::WrongKind) => {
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
                HostFailure::Symlink | HostFailure::WrongKind => DurableError::PathUnsafe,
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
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::SystemTime;

    use futures_executor::block_on;

    use super::memory::MemoryPrivateDir;
    use super::*;

    const HOUR: Duration = Duration::from_secs(60 * 60);

    /// Time that only moves when somebody waits for it.
    struct FakeTime {
        elapsed: Mutex<Duration>,
        sleeps: AtomicU32,
        wall_clock_runs_backwards: bool,
        cancel_after: Option<(u32, CancelToken)>,
    }

    impl FakeTime {
        fn new() -> Self {
            Self {
                elapsed: Mutex::new(Duration::ZERO),
                sleeps: AtomicU32::new(0),
                wall_clock_runs_backwards: false,
                cancel_after: None,
            }
        }

        fn cancelling_after(sleeps: u32, cancel: &CancelToken) -> Self {
            Self {
                cancel_after: Some((sleeps, cancel.clone())),
                ..Self::new()
            }
        }

        fn with_a_wall_clock_that_runs_backwards() -> Self {
            Self {
                wall_clock_runs_backwards: true,
                ..Self::new()
            }
        }

        fn sleeps(&self) -> u32 {
            self.sleeps.load(Ordering::Acquire)
        }
    }

    impl Clock for FakeTime {
        fn now(&self) -> SystemTime {
            let elapsed = self.elapsed();
            if self.wall_clock_runs_backwards {
                SystemTime::UNIX_EPOCH + HOUR - elapsed
            } else {
                SystemTime::UNIX_EPOCH + HOUR + elapsed
            }
        }

        fn elapsed(&self) -> Duration {
            *self.elapsed.lock().expect("no test panics while holding this")
        }
    }

    #[async_trait]
    impl Timer for FakeTime {
        async fn sleep(&self, duration: Duration) {
            *self.elapsed.lock().expect("no test panics while holding this") += duration;
            let slept = self.sleeps.fetch_add(1, Ordering::AcqRel) + 1;
            if let Some((after, cancel)) = &self.cancel_after
                && slept >= *after
            {
                cancel.cancel();
            }
        }
    }

    fn leaf(name: &str) -> LeafName {
        LeafName::new(name).expect("a name that names one entry")
    }

    #[test]
    fn a_path_is_never_accepted_where_a_name_is_required() {
        for refused in ["", ".", "..", "a/b", "..\\b", "/etc/passwd"] {
            assert_eq!(
                LeafName::new(refused),
                Err(UnsafeLeafName(refused.to_owned())),
                "`{refused}` reaches past the directory it was resolved in",
            );
        }
        assert_eq!(leaf("auth.json").as_str(), "auth.json");
        assert_eq!(leaf(".hidden").as_str(), ".hidden");
    }

    #[test]
    fn a_replaced_file_is_readable_only_by_its_owner() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        block_on(store.replace(&leaf("auth.json"), b"{\"token\":\"secret\"}")).expect("a writable directory");

        assert_eq!(dir.read("auth.json").as_deref(), Some(&b"{\"token\":\"secret\"}"[..]));
        assert_eq!(dir.mode_of("auth.json"), Some(Mode::PRIVATE_FILE));
        assert_eq!(
            dir.names(),
            vec!["auth.json".to_owned()],
            "the temporary file is not left behind",
        );
    }

    #[test]
    fn a_failure_before_the_rename_leaves_the_old_contents_exactly_as_they_were() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE);
        dir.faults().fail_file_sync();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        let refused = block_on(store.replace(&leaf("auth.json"), b"new"));

        assert!(
            matches!(refused, Err(DurableError::NotWritten(_))),
            "the caller has to know the old contents are still the live ones, got {refused:?}",
        );
        assert_eq!(dir.read("auth.json").as_deref(), Some(&b"old"[..]));
        assert_eq!(dir.names(), vec!["auth.json".to_owned()]);
    }

    #[test]
    fn a_replacement_that_reached_the_name_but_not_the_disk_is_indeterminate() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE);
        dir.faults().fail_dir_sync();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        let reported = block_on(store.replace(&leaf("auth.json"), b"new"));

        assert!(
            matches!(reported, Err(DurableError::Indeterminate(_))),
            "the rename already happened, so this is not a failure to write, got {reported:?}",
        );
        assert_eq!(
            dir.read("auth.json").as_deref(),
            Some(&b"new"[..]),
            "a reader sees the new contents whether or not they survive a crash",
        );
    }

    #[test]
    fn a_symlink_where_private_state_belongs_is_never_written_through() {
        let dir = MemoryPrivateDir::new();
        dir.put_symlink("auth.json");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        assert_eq!(
            block_on(store.replace(&leaf("auth.json"), b"secret")),
            Err(DurableError::PathUnsafe),
            "following it would write the token wherever the link points",
        );
        assert_eq!(dir.read("auth.json"), None);
    }

    #[test]
    fn a_file_something_else_also_has_a_name_for_is_not_private_state() {
        let dir = MemoryPrivateDir::new();
        dir.put_linked_file("auth.json", &b"old"[..], Mode::PRIVATE_FILE, 2);
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        assert_eq!(
            block_on(store.replace(&leaf("auth.json"), b"new")),
            Err(DurableError::PathUnsafe),
            "the second name belongs to somebody who is not the owner of this one",
        );
    }

    #[test]
    fn a_directory_is_not_mistaken_for_a_file_to_replace() {
        let dir = MemoryPrivateDir::new();
        dir.put_dir("auth.json", Mode::PRIVATE_DIR);
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        assert_eq!(
            block_on(store.replace(&leaf("auth.json"), b"new")),
            Err(DurableError::PathUnsafe),
        );
    }

    #[test]
    fn a_file_nobody_can_write_is_refused_before_anything_is_written() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("auth.json", &b"old"[..], Mode::new(0o400));
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        assert_eq!(
            block_on(store.replace(&leaf("auth.json"), b"new")),
            Err(DurableError::AccessDenied),
        );
        assert_eq!(
            dir.names(),
            vec!["auth.json".to_owned()],
            "nothing is created for a replacement that cannot finish",
        );
    }

    #[test]
    fn a_directory_found_open_to_everyone_is_closed_before_it_is_used() {
        let dir = MemoryPrivateDir::new();
        dir.put_dir("sessions", Mode::new(0o755));
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        let sessions = block_on(store.child(&leaf("sessions"))).expect("an existing directory");

        let stat = block_on(sessions.handle().stat()).expect("a directory that is there");
        assert_eq!(stat.mode, Mode::PRIVATE_DIR);
        assert!(stat.is_private_dir());
    }

    #[test]
    fn a_missing_directory_is_created_private_rather_than_reported_missing() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        let sessions = block_on(store.child(&leaf("sessions"))).expect("a writable directory");

        assert_eq!(dir.names(), vec!["sessions".to_owned()]);
        let stat = block_on(sessions.handle().stat()).expect("the directory just created");
        assert_eq!(stat.mode, Mode::PRIVATE_DIR);
    }

    #[test]
    fn a_symlinked_directory_is_refused_rather_than_entered() {
        let dir = MemoryPrivateDir::new();
        dir.put_symlink("sessions");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);

        assert_eq!(
            block_on(store.child(&leaf("sessions"))).err(),
            Some(DurableError::PathUnsafe),
        );
    }

    #[test]
    fn a_lock_nobody_holds_is_taken_without_waiting() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let held = block_on(store.lock(
            &leaf("sessions.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ))
        .expect("a lock nobody else wants");

        assert_eq!(time.sleeps(), 0);
        assert_eq!(dir.mode_of("sessions.lock"), Some(Mode::PRIVATE_FILE));
        drop(held);
    }

    #[test]
    fn a_reader_that_must_not_create_state_is_told_there_is_no_lock_file() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let held = block_on(store.lock_existing(
            &leaf("usage.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ))
        .expect("asking is not itself a failure");

        assert!(held.is_none());
        assert!(dir.names().is_empty(), "asking created nothing");
    }

    #[test]
    fn a_lock_file_that_is_already_there_is_locked_without_being_created() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("usage.lock", Vec::new(), Mode::PRIVATE_FILE);
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let held = block_on(store.lock_existing(
            &leaf("usage.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ))
        .expect("a lock nobody else wants");

        assert!(held.is_some());
        assert_eq!(time.sleeps(), 0);
    }

    #[test]
    fn a_lock_file_anybody_could_have_written_is_not_locked() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("usage.lock", Vec::new(), Mode::new(0o644));
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let refused = block_on(store.lock_existing(
            &leaf("usage.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ))
        .expect_err("a lock on a file anybody may write locks nothing");

        assert_eq!(refused, LockError::Unavailable(DurableError::PermissionsUnsupported));
    }

    #[test]
    fn a_released_lock_is_free_for_the_next_caller() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();
        let name = leaf("sessions.lock");
        let wait = Duration::from_millis(50);

        let held =
            block_on(store.lock(&name, wait, &time, &time, &CancelToken::new())).expect("a lock nobody else wants");
        held.release();

        block_on(store.lock(&name, wait, &time, &time, &CancelToken::new()))
            .expect("the lock the last caller let go of");
    }

    #[test]
    fn a_lock_somebody_else_holds_is_given_up_on_only_after_the_whole_wait() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
        dir.hold_lock("sessions.lock");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let refused = block_on(store.lock(
            &leaf("sessions.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ));

        assert_eq!(refused.err(), Some(LockError::Busy));
        assert_eq!(time.sleeps(), 5, "the holder is given every chance to finish");
        assert_eq!(time.elapsed(), Duration::from_millis(50));
    }

    #[test]
    fn a_lock_the_holder_let_go_of_is_free_for_the_next_caller() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
        dir.hold_lock("sessions.lock");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        dir.release_lock("sessions.lock");
        let taken = block_on(store.lock(
            &leaf("sessions.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ));

        assert!(taken.is_ok(), "nobody holds it any more");
        assert_eq!(time.sleeps(), 0, "a released lock is taken outright, not waited for");
    }

    #[test]
    fn the_directory_read_back_is_the_one_the_code_under_test_opened() {
        let home = MemoryPrivateDir::new();

        let opened =
            block_on(home.open_or_create_child_dir(&leaf("sessions"), Mode::PRIVATE_DIR)).expect("a directory to make");
        assert!(opened.was_created());
        let made = opened.into_handle();
        block_on(made.open_or_create_child_file(&leaf("marker"), Mode::PRIVATE_FILE)).expect("a file to put in it");
        let read_back = home.dir("sessions").expect("the directory just made");

        assert_eq!(
            read_back.names(),
            vec!["marker".to_owned()],
            "reading a directory back does not replace it"
        );
        assert_eq!(
            home.put_dir("sessions", Mode::PRIVATE_DIR).names(),
            Vec::<String>::new(),
            "and putting one there would have, which is why the reader exists"
        );
    }

    #[test]
    fn a_cancelled_caller_stops_waiting_for_the_lock_between_attempts() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
        dir.hold_lock("sessions.lock");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let cancel = CancelToken::new();
        let time = FakeTime::cancelling_after(1, &cancel);

        let stopped = block_on(store.lock(&leaf("sessions.lock"), Duration::from_secs(60), &time, &time, &cancel));

        assert_eq!(stopped.err(), Some(LockError::Cancelled));
        assert_eq!(
            time.elapsed(),
            Duration::from_millis(10),
            "a cancel is noticed at the next attempt, not at the deadline",
        );
    }

    #[test]
    fn a_host_without_locks_never_pretends_the_lock_was_taken() {
        let dir = MemoryPrivateDir::new();
        dir.faults().refuse_locks();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::new();

        let refused = block_on(store.lock(
            &leaf("sessions.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ));

        assert_eq!(refused.err(), Some(LockError::Unsupported));
    }

    #[test]
    fn the_wait_for_a_lock_ends_even_when_the_wall_clock_runs_backwards() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("sessions.lock", Vec::new(), Mode::PRIVATE_FILE);
        dir.hold_lock("sessions.lock");
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        let time = FakeTime::with_a_wall_clock_that_runs_backwards();
        let started_at = time.now();

        let refused = block_on(store.lock(
            &leaf("sessions.lock"),
            Duration::from_millis(50),
            &time,
            &time,
            &CancelToken::new(),
        ));

        assert!(
            time.now() < started_at,
            "the wall clock has to move the wrong way for this test to mean anything",
        );
        assert_eq!(
            refused.err(),
            Some(LockError::Busy),
            "a deadline read off the wall clock would never arrive here",
        );
        assert_eq!(time.sleeps(), 5);
    }

    #[test]
    fn reading_what_is_not_there_reports_nothing_rather_than_creating_it() {
        let dir = MemoryPrivateDir::new();
        dir.put_symlink("planted");

        assert!(
            block_on(dir.open_child_dir(&leaf("sessions")))
                .expect("the directory is open")
                .is_none()
        );
        assert!(
            block_on(dir.open_child_file(&leaf("api-key")))
                .expect("the directory is open")
                .is_none()
        );
        assert_eq!(
            block_on(dir.open_child_file(&leaf("planted"))).err(),
            Some(HostFailure::Symlink),
            "a link where a file was expected was followed",
        );
        assert_eq!(
            dir.names(),
            vec!["planted".to_owned()],
            "a read made something that was not there",
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_a_file_that_is_absent() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("api-key", b"stored".to_vec(), Mode::PRIVATE_FILE);
        let file = block_on(dir.open_child_file(&leaf("api-key")))
            .expect("the directory is open")
            .expect("the file is there");

        assert_eq!(
            block_on(file.read_all(b"stored".len())).expect("the whole file fits"),
            b"stored",
        );
        assert_eq!(
            block_on(file.read_all(b"stored".len() - 1)).err(),
            Some(HostFailure::TooLarge),
            "a file longer than the limit was truncated instead of refused",
        );

        dir.faults().fail_reads();
        assert!(
            block_on(file.read_all(64)).is_err(),
            "a file that is there and unreadable read as though it were empty",
        );
    }

    #[test]
    fn a_directory_lists_the_names_it_holds() {
        let home = MemoryPrivateDir::new();
        block_on(home.open_or_create_child_file(&leaf("settings.json"), Mode::PRIVATE_FILE))
            .expect("a file can be created");
        block_on(home.open_or_create_child_dir(&leaf("backups"), Mode::PRIVATE_DIR))
            .expect("a directory can be created");

        let mut names = block_on(home.children()).expect("a directory can be listed");
        names.sort();

        assert_eq!(
            names.iter().map(LeafName::as_str).collect::<Vec<_>>(),
            ["backups", "settings.json"]
        );
    }

    #[test]
    fn a_directory_nobody_has_written_to_lists_nothing() {
        let home = MemoryPrivateDir::new();

        assert!(block_on(home.children()).expect("a directory can be listed").is_empty());
    }

    #[test]
    fn a_listing_names_what_is_in_this_directory_and_not_what_is_under_it() {
        let home = MemoryPrivateDir::new();
        let Opened::Created(backups) = block_on(home.open_or_create_child_dir(&leaf("backups"), Mode::PRIVATE_DIR))
            .expect("a directory can be created")
        else {
            panic!("the directory was not there to begin with");
        };
        block_on(backups.open_or_create_child_file(&leaf("settings.json.pre"), Mode::PRIVATE_FILE))
            .expect("a file can be created");

        let names = block_on(home.children()).expect("a directory can be listed");

        assert_eq!(names.iter().map(LeafName::as_str).collect::<Vec<_>>(), ["backups"]);
    }

    #[test]
    fn a_file_replaced_rather_than_written_into_is_a_different_entry() {
        let dir = MemoryPrivateDir::new();
        let store = PrivateStore::new(Arc::clone(&dir) as Arc<dyn PrivateDirHandle>);
        block_on(store.replace(&leaf("state.json"), b"first")).expect("the directory takes it");
        let before = block_on(dir.stat_child(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there");

        block_on(store.replace(&leaf("state.json"), b"second")).expect("the directory takes it");
        let after = block_on(dir.stat_child(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there");

        assert_ne!(before.inode, after.inode);
        assert!(after.modified_ns > before.modified_ns);
    }

    #[test]
    fn writing_into_a_file_keeps_it_the_same_entry_and_moves_its_moment() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("state.json", b"first".to_vec(), Mode::PRIVATE_FILE);
        let before = block_on(dir.stat_child(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there");

        let mut file = block_on(dir.open_child_file(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there");
        block_on(file.write_all(b"second")).expect("the file is open for writing");
        let after = block_on(file.stat()).expect("the file is open");

        assert_eq!(before.inode, after.inode);
        assert!(after.modified_ns > before.modified_ns);
        assert_eq!(after.size, b"second".len() as u64);
    }

    #[test]
    fn a_permission_change_moves_only_the_moment_that_is_about_the_file_itself() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("state.json", b"first".to_vec(), Mode::new(0o644));
        let file = block_on(dir.open_child_file(&leaf("state.json")))
            .expect("the directory is open")
            .expect("the file is there");
        let before = block_on(file.stat()).expect("the file is open");

        block_on(file.set_permissions(Mode::PRIVATE_FILE)).expect("permissions can be set");
        let after = block_on(file.stat()).expect("the file is open");

        assert_eq!(before.modified_ns, after.modified_ns);
        assert!(after.changed_ns > before.changed_ns);
    }

    #[test]
    fn a_window_of_a_file_is_read_without_reading_what_is_before_it() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("log", b"0123456789".to_vec(), Mode::PRIVATE_FILE);
        let file = block_on(dir.open_child_file(&leaf("log")))
            .expect("the directory is open")
            .expect("the file is there");

        assert_eq!(block_on(file.read_range(3, 4)).expect("a window"), b"3456");
        assert_eq!(block_on(file.read_range(8, 100)).expect("a window past the end"), b"89");
        assert!(
            block_on(file.read_range(50, 4))
                .expect("an offset past the end")
                .is_empty()
        );
    }

    #[test]
    fn a_record_written_where_the_last_one_ended_leaves_what_is_before_it_alone() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("ledger", b"first\n".to_vec(), Mode::PRIVATE_FILE);
        let mut file = block_on(dir.open_or_create_child_file(&leaf("ledger"), Mode::PRIVATE_FILE))
            .expect("the directory is open")
            .into_handle();

        block_on(file.write_at(6, b"second\n")).expect("a record can be appended");

        assert_eq!(dir.read("ledger").as_deref(), Some(&b"first\nsecond\n"[..]));
    }

    #[test]
    fn a_write_past_the_end_grows_the_file_to_reach_it() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("ledger", b"ab".to_vec(), Mode::PRIVATE_FILE);
        let mut file = block_on(dir.open_or_create_child_file(&leaf("ledger"), Mode::PRIVATE_FILE))
            .expect("the directory is open")
            .into_handle();

        block_on(file.write_at(4, b"cd")).expect("a file can be grown");

        assert_eq!(dir.read("ledger").as_deref(), Some(&b"ab\0\0cd"[..]));
    }

    #[test]
    fn two_entries_of_one_store_are_told_apart_by_number_and_not_by_store() {
        let dir = MemoryPrivateDir::new();
        dir.put_file("first", b"a".to_vec(), Mode::PRIVATE_FILE);
        dir.put_file("second", b"b".to_vec(), Mode::PRIVATE_FILE);

        let first = block_on(dir.stat_child(&leaf("first")))
            .expect("the directory is open")
            .expect("the entry is there");
        let second = block_on(dir.stat_child(&leaf("second")))
            .expect("the directory is open")
            .expect("the entry is there");

        assert_ne!(first.inode, second.inode);
        assert_eq!(first.device, second.device);
    }

    #[test]
    fn an_entry_of_one_store_is_not_the_entry_of_another_that_shares_its_number() {
        let one = MemoryPrivateDir::new();
        let other = MemoryPrivateDir::new();
        one.put_file("ledger", b"a".to_vec(), Mode::PRIVATE_FILE);
        other.put_file("ledger", b"b".to_vec(), Mode::PRIVATE_FILE);

        let here = block_on(one.stat_child(&leaf("ledger")))
            .expect("the directory is open")
            .expect("the entry is there");
        let there = block_on(other.stat_child(&leaf("ledger")))
            .expect("the directory is open")
            .expect("the entry is there");

        assert_eq!(here.inode, there.inode);
        assert_ne!(here.device, there.device);
    }

    #[test]
    fn a_directory_made_under_a_store_stays_in_that_store() {
        let dir = MemoryPrivateDir::new();
        let child = dir.put_dir("sessions", Mode::PRIVATE_DIR);
        child.put_file("ledger", b"a".to_vec(), Mode::PRIVATE_FILE);

        let root = block_on(dir.stat()).expect("the directory is open");
        let under = block_on(child.stat_child(&leaf("ledger")))
            .expect("the directory is open")
            .expect("the entry is there");

        assert_eq!(root.device, under.device);
    }

    fn child_dir(parent: &dyn PrivateDirHandle, name: &str) -> Arc<dyn PrivateDirHandle> {
        block_on(parent.open_or_create_child_dir(&leaf(name), Mode::PRIVATE_DIR))
            .expect("a writable directory")
            .into_handle()
    }

    fn write_file(parent: &dyn PrivateDirHandle, name: &str) {
        block_on(parent.open_or_create_child_file(&leaf(name), Mode::PRIVATE_FILE)).expect("a writable directory");
    }

    #[test]
    fn a_staged_directory_is_moved_whole_into_the_place_it_belongs() {
        let root = MemoryPrivateDir::new();
        let staging = child_dir(root.as_ref(), "staging");
        write_file(staging.as_ref(), "record.json");

        block_on(staging.rename_child_into(&leaf("record.json"), root.as_ref(), &leaf("record.json")))
            .expect("both directories are this host's");

        assert!(
            block_on(staging.stat_child(&leaf("record.json")))
                .expect("a readable directory")
                .is_none()
        );
        assert!(
            block_on(root.stat_child(&leaf("record.json")))
                .expect("a readable directory")
                .is_some()
        );
    }

    #[test]
    fn a_name_already_taken_refuses_an_exclusive_rename_rather_than_replacing_it() {
        let root = MemoryPrivateDir::new();
        child_dir(root.as_ref(), "s1");
        let staging = child_dir(root.as_ref(), "creating+a");
        write_file(staging.as_ref(), "events.jsonl");

        let failure = block_on(root.rename_child_exclusive(&leaf("creating+a"), &leaf("s1")))
            .expect_err("the name is already taken");

        assert_eq!(failure, HostFailure::AlreadyExists);
        assert!(
            block_on(root.stat_child(&leaf("creating+a")))
                .expect("a readable directory")
                .is_some(),
            "a refused rename leaves the staged directory where it was"
        );
    }

    #[test]
    fn moving_a_name_that_is_not_there_finds_nothing_to_move() {
        let root = MemoryPrivateDir::new();
        let staging = child_dir(root.as_ref(), "staging");

        let failure = block_on(staging.rename_child_into(&leaf("gone"), root.as_ref(), &leaf("gone")))
            .expect_err("nothing is there to move");

        assert_eq!(failure, HostFailure::NotFound);
    }

    #[test]
    fn everything_under_an_abandoned_directory_goes_with_it() {
        let root = MemoryPrivateDir::new();
        let abandoned = child_dir(root.as_ref(), "abandoned");
        write_file(abandoned.as_ref(), "record.json");
        let deeper = child_dir(abandoned.as_ref(), "images");
        write_file(deeper.as_ref(), "shot.png");

        block_on(root.remove_child_tree(&leaf("abandoned"))).expect("a writable directory");

        assert!(
            block_on(root.stat_child(&leaf("abandoned")))
                .expect("a readable directory")
                .is_none()
        );
    }

    #[test]
    fn a_directory_that_was_already_removed_is_not_removed_again() {
        let root = MemoryPrivateDir::new();

        block_on(root.remove_child_tree(&leaf("never-there"))).expect("nothing to remove");
    }
}

#[cfg(test)]
mod selected_profile_tests {
    use super::*;
    use crate::private_state::memory::MemoryPrivateDir;
    use trogonai_harness_types::Profile;

    #[test]
    fn explicit_profile_context_preserves_clones_and_stops_at_child_capabilities() {
        let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let parent = PrivateStore::new(root);
        assert_eq!(parent.profile_directory().as_str(), ".trogonai-agent");
        let profile = Profile::at("/profiles/work");
        let parent = parent.with_profile(&profile).unwrap();
        let cloned = parent.clone();
        assert_eq!(cloned.profile(), Some(&profile));
        assert_eq!(cloned.profile_directory().as_str(), "work");
        let child = futures_executor::block_on(cloned.child(&cloned.profile_directory())).unwrap();
        assert!(child.profile().is_none());
        assert_eq!(child.profile_directory().as_str(), ".trogonai-agent");
        assert!(
            futures_executor::block_on(child.handle().open_child_dir(&LeafName::new("work").unwrap()))
                .unwrap()
                .is_none()
        );
        let reopened = futures_executor::block_on(parent.existing_child(&parent.profile_directory()))
            .unwrap()
            .unwrap();
        assert!(reopened.profile().is_none());
    }

    #[test]
    fn invalid_explicit_profile_context_is_not_replaced_by_default() {
        let root: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        assert!(matches!(
            PrivateStore::new(root).with_profile(&Profile::at("relative")),
            Err(DurableError::PathUnsafe)
        ));
    }
}
