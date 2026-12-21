//! Walking a path one directory at a time, holding each one open.
//!
//! [`FileSystem`](crate::fs::FileSystem) answers questions about whole paths,
//! which means the host resolves every component again on every call. Between
//! two of those calls a directory can be replaced by a link, and the answer to
//! the first question stops describing what the second one touches. A mutation
//! authorized against one directory and performed in another is exactly that
//! gap, and no amount of care at the call site closes it, because the name is
//! all the call site has.
//!
//! Separate from [`FileSystem`](crate::fs::FileSystem) rather than more methods
//! on it, so that a host which cannot hand out handles says so by not
//! implementing this at all. A defaulted method falling back to a path lookup
//! would keep every caller compiling while quietly giving up the one property
//! the caller came for.
//!
//! # Blocking
//!
//! The methods are `async`, but an implementation may block the thread that
//! polls them for as long as the filesystem takes: the native one makes each
//! syscall inline. A future here may also finish on its first poll without
//! ever yielding. So the traits promise nothing about the thread, and offloading
//! is the caller's job, done once at its own boundary:
//!
//! - A caller on an async executor thread that other work shares runs the walk
//!   on a blocking pool, such as `tokio::task::spawn_blocking`, rather than
//!   awaiting these methods directly.
//! - A caller already on a thread of its own, such as a blocking pool thread
//!   or a plain synchronous test, may drive them where it is.
//!
//! An implementation whose futures really yield is welcome, but it is not
//! required to, and a caller may not rely on it doing so.

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_types::FileIdentity;

pub use crate::child_entry::ChildEntry;
use crate::fs::{FsError, Metadata};
use crate::{DirectoryChildrenBatch, DirectoryEntryLimit};

/// What a name inside an open directory turned out to be.
pub enum Child {
    /// A directory, now open in its own right.
    Directory(Box<dyn Directory>),
    /// A symbolic link, left unfollowed.
    ///
    /// Reported rather than resolved because only the caller knows whether
    /// following it would leave the area it is allowed to touch, and by the time
    /// the host had followed it that question would already be unanswerable.
    SymLink,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Directory(_) => f.write_str("Directory"),
            Self::SymLink => f.write_str("SymLink"),
        }
    }
}

/// Whether opening a regular file follows a symbolic link in the final path
/// component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalSymlinkPolicy {
    /// Refuse a final symbolic link.
    NoFollow,
    /// Follow a final symbolic link.
    ///
    /// Following the link does not authorize its target. Callers that make a
    /// policy decision about the target must use
    /// [`OpenedRegularFile::path_evidence`] before acting on the bytes.
    Follow,
}

/// Why an open file handle could not report a usable absolute path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the open file handle has no usable absolute path")]
pub struct HandlePathUnavailableError;

/// A regular file held open for reading.
///
/// The handle, not the path used to open it, is the identity of the read. A
/// rename or replacement after the open therefore cannot redirect the bytes.
///
/// Every method may block its thread; see [Blocking](self#blocking).
#[async_trait]
pub trait OpenedRegularFile: Send + Sync {
    /// Describes the held file itself.
    ///
    /// Read from the handle rather than from the path that opened it, so a
    /// replacement after the open cannot make the size and modification time
    /// describe different bytes from [`Self::read_prefix`].
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the held file cannot be described.
    async fn metadata(&self) -> Result<Metadata, FsError>;

    /// Reads at most `limit` bytes from the start of this file.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the held file cannot be read.
    async fn read_prefix(&self, limit: usize) -> Result<Vec<u8>, FsError> {
        self.read_range(0, limit).await
    }

    /// Reads at most `limit` bytes beginning at `offset` from the held file.
    ///
    /// The read is positional, so concurrent reads through the same resource do
    /// not share or mutate a stream cursor.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the held file cannot be read.
    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError>;

    /// Describes the held file in the detail needed for revision checks.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the held file cannot be described.
    async fn state(&self) -> Result<EntryState, FsError>;

    /// Returns absolute path evidence reported by this handle.
    ///
    /// A deleted handle fails closed even when the platform can still read its
    /// old bytes. The returned path is evidence, not authorization: a caller
    /// that followed a final link still decides whether this target is allowed.
    ///
    /// # Errors
    ///
    /// Returns [`HandlePathUnavailableError`] when the handle was deleted, the host
    /// cannot recover its path, or the reported path is not absolute.
    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError>;
}

/// One directory, held open.
///
/// Every question is asked of the handle and answered about a name directly
/// inside it, so nothing here re-resolves a path the caller already walked.
///
/// Every method may block its thread; see [Blocking](self#blocking).
#[async_trait]
pub trait Directory: Send + Sync + Any {
    /// Returns this implementation for same-tree descriptor operations.
    fn as_any(&self) -> &dyn Any;

    /// Duplicates this held directory capability.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the descriptor cannot be duplicated.
    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError>;
    /// Opens a child directory, refusing to follow a link in its place.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when the name is free, and
    /// [`FsError::WrongKind`] when it is taken by something that is neither a
    /// directory nor a link.
    async fn open_child(&self, name: &str) -> Result<Child, FsError>;

    /// Which file a child name points at, without following a link.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when nothing is there.
    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError>;

    /// What a child link says, verbatim and unresolved.
    ///
    /// The text is what the link holds, so it may be relative, may climb, and
    /// may name nothing at all. Resolving it is the caller's job precisely
    /// because the answer decides whether the walk is still inside its bounds.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::WrongKind`] when the name is not a link.
    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError>;

    /// Every name directly inside this directory.
    ///
    /// Unordered, because the platform's order is its own business and a caller
    /// that shows a listing to a person sorts it anyway.
    ///
    /// A name whose bytes are not UTF-8 is left out. Nothing above this layer
    /// can act on such a name: it cannot be a skill, a rule pattern, or a path
    /// in a tool call, all of which are text by the time they arrive. Reporting
    /// it lossily would be worse, because the lossy form names a different file.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the directory cannot be read at all. A single
    /// unreadable child is not an error: it is a kind of [`FileKind::Other`].
    async fn children(&self) -> Result<Vec<ChildEntry>, FsError>;

    /// Acquires children through this held directory under a raw name limit.
    ///
    /// At most `limit` actual names are retained before UTF-8 projection, with
    /// at most one further actual name observed to distinguish limited coverage.
    /// Opaque names consume capacity but are not converted lossily. Lookahead
    /// does not resolve child kinds. Native administrative dot records have a
    /// separate finite allowance of one `.` and one `..`.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::Unsupported`] unless the host supports bounded held
    /// acquisition. The default never calls eager [`Directory::children`].
    /// Observed iterator or child-kind failures must fail the batch.
    async fn children_bounded(&self, _limit: DirectoryEntryLimit) -> Result<DirectoryChildrenBatch, FsError> {
        Err(FsError::Unsupported)
    }

    /// Reads at most `limit` bytes from the start of a child file.
    ///
    /// Refuses to follow a link in the child's place, so a name that was a file
    /// when it was listed and a link when it was read fails instead of reading
    /// whatever the link points at.
    ///
    /// A short answer does not by itself mean the file was longer, exactly as in
    /// [`FileSystem::read_prefix`](crate::fs::FileSystem::read_prefix).
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when nothing is there, and
    /// [`FsError::WrongKind`] when the name is a link, a directory, or anything
    /// else that is not a regular file.
    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError>;

    /// Opens an existing regular file for reading and holds that file open.
    ///
    /// `path` is resolved relative to this directory unless it is absolute.
    /// Intermediate links follow the host filesystem's ordinary rules; only
    /// the final component is controlled by `final_symlink`. Hardlinks are
    /// accepted because this is a read, unlike a durable replacement whose
    /// target must have exactly one name.
    ///
    /// The open must not wait on a FIFO or another special file that races the
    /// kind check. The returned handle has already been confirmed to be a
    /// regular file.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when nothing is there,
    /// [`FsError::WrongKind`] for a special file or a refused final link, and
    /// another [`FsError`] when the host cannot open it.
    async fn open_read_only_regular(
        &self,
        path: &Path,
        final_symlink: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError>;

    /// Which directory this handle is.
    ///
    /// This is the identity an authorization is recorded against. Read off the
    /// handle rather than off the path that opened it, so that it describes the
    /// directory the caller is actually holding.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host cannot tell files apart at all.
    async fn identity(&self) -> Result<FileIdentity, FsError>;

    /// What a child name is, in the detail a commit checks.
    ///
    /// Nothing is followed, exactly as in [`Directory::child_identity`]: a link
    /// standing where the target was is described as a link, and the caller is
    /// the one that decides what that means.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when nothing is there.
    async fn child_state(&self, name: &str) -> Result<EntryState, FsError>;

    /// Creates a child directory, refusing to accept one already there.
    ///
    /// Refusing matters because the caller creates a directory precisely when
    /// its authorization said there was none. A name that has become occupied
    /// in between is a changed path, and silently accepting it would let the
    /// mutation land under a directory nobody approved.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::AlreadyExists`] when the name is taken.
    async fn create_child_dir(&self, name: &str) -> Result<(), FsError>;

    /// Removes an empty child directory.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotEmpty`] when it still holds names, and
    /// [`FsError::NotFound`] when it is already gone.
    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError>;

    /// Removes a child file, following nothing.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when nothing is there, and
    /// [`FsError::WrongKind`] when the name is a directory.
    async fn remove_child_file(&self, name: &str) -> Result<(), FsError>;

    /// Creates a child file nothing else holds, and opens it for writing.
    ///
    /// Refuses to replace anything, so the name it returns under is a name only
    /// this caller knows. That is what makes the content it writes there safe to
    /// rename over a target: nobody else could have opened it in between.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::AlreadyExists`] when the name is taken.
    async fn create_child_file(&self, name: &str, permissions: FilePermissions)
    -> Result<Box<dyn StagedFile>, FsError>;

    /// Renames one child over another, both inside this directory.
    ///
    /// Both names are resolved against this handle, so the rename lands in the
    /// directory the caller checked rather than wherever the path to it now
    /// leads. Replacing an existing name is what makes the commit atomic: a
    /// reader sees either the whole old file or the whole new one.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::NotFound`] when the source is gone.
    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError>;

    /// Renames one child into another held directory.
    ///
    /// When `replace` is false, the destination must remain absent through the
    /// atomic rename. Both directory arguments remain descriptor-relative.
    ///
    /// # Errors
    ///
    /// Returns [`FsError::AlreadyExists`] when replacement is forbidden and the
    /// destination is occupied, or another [`FsError`] when the move fails.
    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError>;
}

/// A host that can hand out directory handles.
///
/// Opening the root, like every [`Directory`] method, may block its thread;
/// see [Blocking](self#blocking).
#[async_trait]
pub trait DirectoryTree: Send + Sync {
    /// Opens the filesystem root.
    ///
    /// The root is the only starting point a bounded walk takes, because it is
    /// the only name whose meaning cannot have been arranged by whoever supplied
    /// the path.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host refuses to open it.
    async fn root(&self) -> Result<Box<dyn Directory>, FsError>;
}

/// The permission bits an entry carries.
///
/// A value object rather than a bare number because only three questions are
/// ever asked of it: whether anything may write to the entry, whether two
/// entries carry the same bits, and what to hand back to the host when a new
/// file has to end up carrying them. Nothing above this layer takes a mode
/// apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilePermissions(u32);

impl FilePermissions {
    /// What a newly created file carries when nothing says otherwise.
    ///
    /// The platform narrows this by the process mask, which is why a file that
    /// has to end up matching another file's bits is set explicitly after it is
    /// created rather than only asked for at creation.
    pub const DEFAULT_FILE: Self = Self(0o666);

    /// The bits the host reported, with the file-type bits dropped.
    #[must_use]
    pub const fn from_mode(mode: u32) -> Self {
        Self(mode & 0o7777)
    }

    /// The bits, in the form the host takes them.
    #[must_use]
    pub const fn mode(self) -> u32 {
        self.0
    }

    /// Whether anything at all may write to the entry.
    #[must_use]
    pub const fn is_writable(self) -> bool {
        self.0 & 0o222 != 0
    }
}

/// What a name inside a directory is, in the detail a commit has to check.
///
/// [`Directory::child_identity`] answers which entry a name points at, which is
/// what a walk needs. A commit needs more: it replaces one file with another and
/// has to know that the file it staged is still the size it wrote, still carries
/// the bits it set, and is still reachable under one name only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryState {
    /// Which entry this is, independent of the name used to reach it.
    pub identity: FileIdentity,
    /// The size in bytes, which is zero for anything that is not a file.
    pub size: u64,
    /// How many names in the filesystem reach this entry.
    ///
    /// A staged file is written under a name nothing else knows, so a second
    /// name appearing on it means someone else found it. Committing it anyway
    /// would hand the caller's content to whoever holds the other name.
    pub names: u64,
    /// The permission bits.
    pub permissions: FilePermissions,
}

/// A file being written before it is given its name.
///
/// The handle is the whole point. A commit writes content under a temporary
/// name, checks that what it wrote is what is there, and only then renames it
/// over the target. Every one of those steps has to reach the same file, and a
/// name cannot promise that: between the write and the check the name can be
/// made to point elsewhere. Reads and writes therefore go through the handle,
/// and the name is used only for the rename that ends the sequence.
#[async_trait]
pub trait StagedFile: Send + Sync {
    /// Appends bytes at the current end of the file.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host refuses the write or accepts less than
    /// all of it.
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), FsError>;

    /// Sets the permission bits on the file itself.
    ///
    /// Separate from creation because the platform narrows the bits asked for at
    /// creation by the process mask, and a replacement that has to keep the
    /// destination's bits cannot accept that narrowing.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host refuses.
    async fn set_permissions(&mut self, permissions: FilePermissions) -> Result<(), FsError>;

    /// Makes the content durable before anything is renamed over it.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host cannot promise the content survived.
    async fn sync(&mut self) -> Result<(), FsError>;

    /// What the file is now, read off the handle.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host cannot describe it.
    async fn state(&self) -> Result<EntryState, FsError>;

    /// Reads the whole file back through the handle.
    ///
    /// Here the content is already bounded by the preparation limit and the caller is already
    /// holding it, so the copy is bounded too, and the caller does the comparing rather than
    /// the host.
    ///
    /// # Errors
    ///
    /// Returns [`FsError`] when the host cannot read it back.
    async fn read_all(&self) -> Result<Vec<u8>, FsError>;
}
