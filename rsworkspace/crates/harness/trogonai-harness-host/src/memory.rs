//! An in-memory host.
//!
//! Every effect is observable and nothing touches the real machine, so core
//! crates can be tested without a filesystem, a network, or a clock. WASM
//! embedders that keep state on the JS side can use the same pieces.

pub use crate::memory_journal::MemoryJournalStore;
pub use crate::memory_script::{ScriptedAction, ScriptedSandbox};

#[cfg(test)]
#[path = "memory_directory_batch_tests.rs"]
mod directory_batch_tests;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::num::NonZeroUsize;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;

use trogonai_harness_types::{FileIdentity, FileKind};

use crate::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalSessionError, TerminalSessions,
    TerminalSignal, TerminalSize,
};
use crate::{
    Attached, AttachedProcess, CancelToken, Capabilities, Child, ChildEntry, Clock, Command, Directory, DirectoryBatch,
    DirectoryCoverage, DirectoryEntryLimit, DirectoryTree, Entropy, EntryState, ExecutablePathError, ExitStatus,
    FilePermissions, FileSystem, FinalSymlinkPolicy, FsError, HandlePathUnavailable, Host, HostBuilder, HttpError,
    HttpRequest, HttpResponse, HttpTransport, LaunchOutcome, Loopback, LoopbackError, LoopbackOpener, Metadata,
    NoSecretStore, NoUrlOpener, OpenedRegularFile, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn,
    ProcessAttach, ProcessError, RunningExecutable, SecretError, SecretStore, StagedFile, Timer, UrlOpener,
};

/// The one device an in-memory filesystem has.
///
/// Not zero, so that a test asserting on a device number cannot pass against a
/// value some other code left unset.
const MEMORY_DEVICE: u64 = 1;

/// How many links a single resolution may be chased through.
///
/// A map can hold a cycle just as a disk can, and a double that spun on one
/// would hang the test rather than fail it.
const MAX_LINK_HOPS: usize = 40;

/// A clock that starts at the Unix epoch and only moves when told to.
#[derive(Debug, Clone, Default)]
pub struct FixedClock {
    offset: Arc<Mutex<Duration>>,
}

impl FixedClock {
    /// A clock sitting at the epoch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves time forward.
    pub fn advance(&self, by: Duration) {
        let mut offset = self.offset.lock().expect("clock poisoned");
        *offset += by;
    }
}

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + *self.offset.lock().expect("clock poisoned")
    }

    fn elapsed(&self) -> Duration {
        *self.offset.lock().expect("clock poisoned")
    }
}

/// A timer that moves a [`FixedClock`] instead of waiting.
///
/// A loop that gives up after a deadline is a loop worth testing, and testing
/// it against a real clock means really waiting. Sleeping here is the only
/// thing that moves time, so a wait that would have taken two seconds takes
/// however many polls it takes and no wall-clock time at all.
#[derive(Debug, Clone, Default)]
pub struct FixedTimer {
    /// The clock every sleep moves.
    clock: FixedClock,
}

impl FixedTimer {
    /// A timer that moves this clock.
    #[must_use]
    pub fn on(clock: FixedClock) -> Self {
        Self { clock }
    }

    /// The clock it moves.
    #[must_use]
    pub const fn clock(&self) -> &FixedClock {
        &self.clock
    }
}

#[async_trait]
impl Timer for FixedTimer {
    async fn sleep(&self, duration: Duration) {
        self.clock.advance(duration);
        YieldOnce::default().await;
    }
}

/// A future that hands control back to the executor exactly once.
///
/// Moving a clock forward is not the part of sleeping the code under test
/// depends on: waiting is also how a task lets the work it is racing run. A
/// `sleep` that returns without ever yielding lets a poll loop built on it
/// spin inside a single `poll` forever, so the future it is being raced
/// against is never polled at all. `bounded::cancellation` is exactly that
/// loop, which made every test reaching `run_bounded` on this timer hang
/// instead of fail.
#[derive(Default)]
struct YieldOnce {
    /// Whether the executor has already been given its turn.
    yielded: bool,
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.yielded {
            return Poll::Ready(());
        }
        self.yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Entropy that hands out the bytes it was told to, over and over.
///
/// A test that asserts on a name holding a nonce has to know what the nonce
/// will be. The pattern repeats to fill whatever length is asked for, so one
/// short pattern names a copy, a session and a temporary file alike.
#[derive(Debug, Clone)]
pub struct FixedEntropy {
    pattern: Vec<u8>,
}

impl FixedEntropy {
    /// A source that repeats these bytes.
    ///
    /// # Panics
    ///
    /// Panics on an empty pattern, which would fill nothing and leave a caller
    /// naming things after whatever was already in its buffer.
    #[must_use]
    pub fn repeating(pattern: impl Into<Vec<u8>>) -> Self {
        let pattern = pattern.into();
        assert!(!pattern.is_empty(), "entropy needs at least one byte to give");
        Self { pattern }
    }

    /// A source that hands out zeroes.
    #[must_use]
    pub fn zeroed() -> Self {
        Self::repeating([0])
    }
}

impl Entropy for FixedEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = self.pattern[index % self.pattern.len()];
        }
    }
}

/// Entropy that never repeats itself, without reaching the platform.
///
/// `FixedEntropy` names a nonce a test can assert on, but every draw from it is
/// the same draw. Anything that mints two identifiers in one test - two
/// sessions, a session and the file backing it - collides under it for a reason
/// that has nothing to do with the code under test. This source stays
/// deterministic while giving each draw a value of its own.
#[derive(Debug, Default)]
pub struct SequentialEntropy {
    drawn: AtomicU64,
}

impl SequentialEntropy {
    /// A source whose first draw is zero.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Entropy for SequentialEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        let draw = self.drawn.fetch_add(1, Ordering::Relaxed);
        for (index, byte) in bytes.iter_mut().enumerate() {
            // Mixing the position in keeps a long buffer from being the same
            // byte repeated, which would make two draws differ in one place.
            #[allow(clippy::cast_possible_truncation)]
            let position = index as u64;
            *byte = (draw.wrapping_mul(0x9e37_79b9_7f4a_7c15).wrapping_add(position) >> 24) as u8;
        }
    }
}

/// A running executable that is wherever the test said it was.
///
/// An upgrade writes over the binary it is running as, so where that binary is
/// decides which file the test should find replaced. Asking the real platform
/// would name the test runner, and replacing the test runner is not a thing a
/// test should be able to do by accident.
#[derive(Clone, Debug)]
pub struct FixedExecutable {
    reported: Result<PathBuf, ExecutablePathError>,
}

impl FixedExecutable {
    /// A program running from `path`.
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            reported: Ok(path.into()),
        }
    }

    /// A platform that will not say where the program came from.
    #[must_use]
    pub fn unknown() -> Self {
        Self {
            reported: Err(ExecutablePathError::NotFound),
        }
    }
}

impl RunningExecutable for FixedExecutable {
    fn reported_path(&self) -> Result<PathBuf, ExecutablePathError> {
        self.reported.clone()
    }
}

/// What one stored entry is.
///
/// Carries an inode so that identity is a property of the file rather than of
/// the name it is filed under, which is the distinction
/// [`FileSystem::entry_identity`] exists to draw. A double that answered the
/// identity question with the path would make every test of a swapped directory
/// pass for the wrong reason.
#[derive(Debug, Clone)]
struct StoredFile {
    inode: u64,
    bytes: Vec<u8>,
    /// The bits the entry carries.
    ///
    /// A map has no permissions of its own, and a commit that has to leave the
    /// replacement carrying what the destination carried needs somewhere to
    /// read them from and somewhere to put them back.
    permissions: FilePermissions,
    /// When the file was last modified, for the callers that compare timestamps.
    ///
    /// `None` unless a test says otherwise, and a write clears it. A double that
    /// invented a modification time would let a freshness check pass without
    /// anything having been told what fresh means.
    modified: Option<SystemTime>,
}

/// What one stored link is.
///
/// The target is held verbatim, so a relative link stays relative and a link
/// pointing at nothing stays dangling. Storing where a link *lands* would answer
/// the resolver's question for it, and the resolver is the thing under test.
#[derive(Debug, Clone)]
struct StoredLink {
    inode: u64,
    target: PathBuf,
}

#[derive(Debug, Default)]
struct ChildIndex(BTreeMap<PathBuf, BTreeMap<OsString, NonZeroUsize>>);

impl ChildIndex {
    fn add(&mut self, path: &Path) {
        let mut child = path;
        while let Some(parent) = child.parent() {
            if let Some(name) = child.file_name() {
                self.0
                    .entry(parent.to_path_buf())
                    .or_default()
                    .entry(name.to_os_string())
                    .and_modify(|count| {
                        *count = count.checked_add(1).expect("memory child references fit usize");
                    })
                    .or_insert(NonZeroUsize::MIN);
            }
            child = parent;
        }
    }

    fn remove(&mut self, path: &Path) {
        let mut child = path;
        while let Some(parent) = child.parent() {
            if let Some(name) = child.file_name() {
                let children = self.0.get_mut(parent).expect("stored names are indexed");
                let count = children.get_mut(name).expect("stored child is indexed");
                if count.get() == 1 {
                    children.remove(name);
                } else {
                    *count = NonZeroUsize::new(count.get() - 1).expect("other names retain the child");
                }
                if children.is_empty() {
                    self.0.remove(parent);
                }
            }
            child = parent;
        }
    }
}

/// Everything the in-memory filesystem holds.
#[derive(Debug, Default)]
struct Contents {
    children: ChildIndex,
    files: BTreeMap<PathBuf, StoredFile>,
    links: BTreeMap<PathBuf, StoredLink>,
    /// Directories created outright, which is the only way an empty one can
    /// exist in a map keyed by what is stored.
    created: BTreeSet<PathBuf>,
    /// Inodes handed to directories, which mostly exist only by implication and
    /// so cannot be numbered until something asks about one.
    directories: BTreeMap<PathBuf, u64>,
    /// Paths this host answers about the way an operating system that will not
    /// let you near them does.
    refused: BTreeSet<PathBuf>,
    next_inode: u64,
}

impl Contents {
    fn validate_private_file_mutation(&self, path: &Path) -> Result<(), crate::private_state::DurableError> {
        use crate::private_state::DurableError;
        if path
            .file_name()
            .is_some_and(|name| name == ".trogonai-private-mutation.lock")
            || path.ancestors().any(|part| self.links.contains_key(part))
            || path.ancestors().skip(1).any(|part| self.files.contains_key(part))
            || self.is_directory(path)
        {
            return Err(DurableError::PathUnsafe);
        }
        if let Some(file) = self.files.get(path) {
            if self.files.values().filter(|entry| entry.inode == file.inode).count() != 1 {
                return Err(DurableError::PathUnsafe);
            }
            if !file.permissions.is_writable() {
                return Err(DurableError::AccessDenied);
            }
        }
        self.permitted(path).map_err(|_| DurableError::AccessDenied)
    }
    /// Whether the host will answer about this path at all.
    fn permitted(&self, path: &Path) -> Result<(), FsError> {
        if self.refused.contains(path) {
            return Err(FsError::PermissionDenied(path.to_path_buf()));
        }
        Ok(())
    }

    fn allocate(&mut self) -> u64 {
        self.next_inode += 1;
        self.next_inode
    }

    fn insert(&mut self, path: PathBuf, bytes: Vec<u8>) {
        let (inode, permissions) = match self.files.get(&path) {
            Some(existing) => (existing.inode, existing.permissions),
            None => (self.allocate(), FilePermissions::DEFAULT_FILE),
        };
        self.put_file(
            path,
            StoredFile {
                inode,
                bytes,
                permissions,
                modified: None,
            },
        );
    }

    fn put_file(&mut self, path: PathBuf, stored: StoredFile) {
        if self.files.insert(path.clone(), stored).is_none() {
            self.children.add(&path);
        }
    }

    fn take_file(&mut self, path: &Path) -> Option<StoredFile> {
        let stored = self.files.remove(path)?;
        self.children.remove(path);
        Some(stored)
    }

    fn put_link(&mut self, path: PathBuf, stored: StoredLink) {
        if self.links.insert(path.clone(), stored).is_none() {
            self.children.add(&path);
        }
    }

    fn take_link(&mut self, path: &Path) -> Option<StoredLink> {
        let stored = self.links.remove(path)?;
        self.children.remove(path);
        Some(stored)
    }

    fn add_directory(&mut self, path: PathBuf) {
        if self.created.insert(path.clone()) {
            self.children.add(&path);
        }
    }

    fn remove_directory(&mut self, path: &Path) {
        if self.created.remove(path) {
            self.children.remove(path);
        }
    }

    /// What a stored name is, in the detail a commit checks.
    ///
    /// Every stored file answers with one name, because a map keyed by path
    /// cannot hold two names for one entry. That is the honest answer for this
    /// double rather than a convenient one: the check a caller runs against it
    /// is about a second name appearing, and here one never can.
    fn state(&mut self, path: &Path) -> Result<EntryState, FsError> {
        let identity = self.identity(path)?;
        let (size, permissions) = self
            .files
            .get(path)
            .map_or((0, FilePermissions::DEFAULT_FILE), |stored| {
                (stored.bytes.len() as u64, stored.permissions)
            });
        Ok(EntryState {
            identity,
            size,
            names: 1,
            permissions,
        })
    }

    fn link(&mut self, path: PathBuf, target: PathBuf) {
        let inode = self.allocate();
        self.put_link(path, StoredLink { inode, target });
    }

    /// Every name the map holds, of any kind.
    fn names(&self) -> impl Iterator<Item = &PathBuf> {
        self.files.keys().chain(self.links.keys()).chain(self.created.iter())
    }

    /// Whether anything at all already answers to this name.
    fn occupied(&self, path: &Path) -> bool {
        self.files.contains_key(path) || self.links.contains_key(path) || self.is_directory(path)
    }

    fn is_directory(&self, path: &Path) -> bool {
        if self.files.contains_key(path) || self.links.contains_key(path) {
            return false;
        }
        self.created.contains(path)
            || self.children.0.contains_key(path)
            || (path.as_os_str().is_empty()
                && (!self.files.is_empty() || !self.links.is_empty() || !self.created.is_empty()))
    }

    fn directory_inode(&mut self, path: &Path) -> u64 {
        if let Some(inode) = self.directories.get(path) {
            return *inode;
        }
        let inode = self.allocate();
        self.directories.insert(path.to_path_buf(), inode);
        inode
    }

    /// Where a name lands once every link along it has been followed.
    ///
    /// `None` means the chain never ended. A name that simply is not there
    /// resolves fine; whether anything is at the far end is a separate question,
    /// and the callers that care ask it afterwards.
    fn resolve(&self, path: &Path) -> Option<PathBuf> {
        let mut hops = 0_usize;
        let mut walked = PathBuf::from("/");
        let mut pending = stack_of(&trogonai_harness_types::path::normalize(path));

        while let Some(name) = pending.pop() {
            let candidate = walked.join(&name);
            let Some(stored) = self.links.get(&candidate) else {
                walked = candidate;
                continue;
            };

            hops += 1;
            if hops > MAX_LINK_HOPS {
                return None;
            }
            let base = if stored.target.is_absolute() {
                PathBuf::from("/")
            } else {
                walked
            };
            pending.extend(stack_of(&trogonai_harness_types::path::normalize(
                &base.join(&stored.target),
            )));
            walked = PathBuf::from("/");
        }

        Some(walked)
    }

    /// Moves every name under `from` to sit under `to` instead.
    fn rekey(&mut self, from: &Path, to: &Path) {
        let moved = |path: &Path| {
            path.strip_prefix(from).ok().map(|rest| {
                if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                }
            })
        };

        let files: Vec<PathBuf> = self.files.keys().cloned().collect();
        for path in files {
            if let Some(target) = moved(&path)
                && let Some(stored) = self.take_file(&path)
            {
                self.put_file(target, stored);
            }
        }
        let links: Vec<PathBuf> = self.links.keys().cloned().collect();
        for path in links {
            if let Some(target) = moved(&path)
                && let Some(stored) = self.take_link(&path)
            {
                self.put_link(target, stored);
            }
        }
        let directories: Vec<PathBuf> = self.directories.keys().cloned().collect();
        for path in directories {
            if let Some(target) = moved(&path)
                && let Some(inode) = self.directories.remove(&path)
            {
                self.directories.insert(target, inode);
            }
        }
        let created: Vec<PathBuf> = self.created.iter().cloned().collect();
        for path in created {
            if let Some(target) = moved(&path) {
                self.remove_directory(&path);
                self.add_directory(target);
            }
        }
    }

    /// Which file a name points at, without following a link.
    fn identity(&mut self, path: &Path) -> Result<FileIdentity, FsError> {
        if let Some(stored) = self.files.get(path) {
            return Ok(FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: MEMORY_DEVICE,
                inode: stored.inode,
                kind: FileKind::File,
            });
        }
        if let Some(stored) = self.links.get(path) {
            return Ok(FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: MEMORY_DEVICE,
                inode: stored.inode,
                kind: FileKind::SymLink,
            });
        }
        if self.is_directory(path) {
            return Ok(FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: MEMORY_DEVICE,
                inode: self.directory_inode(path),
                kind: FileKind::Directory,
            });
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }
}

/// A filesystem held in a map.
#[derive(Debug, Clone, Default)]
pub struct MemoryFileSystem {
    contents: Arc<Mutex<Contents>>,
    mutation_locks: Arc<Mutex<BTreeMap<PathBuf, Arc<crate::private_state::memory::MemoryPrivateDir>>>>,
}

impl MemoryFileSystem {
    /// An empty filesystem.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds a text file, bypassing the async trait for terse test setup.
    #[must_use]
    pub fn with_file(self, path: impl Into<PathBuf>, contents: impl AsRef<str>) -> Self {
        self.contents
            .lock()
            .expect("fs poisoned")
            .insert(path.into(), contents.as_ref().as_bytes().to_vec());
        self
    }

    /// Seeds a file from raw bytes, for contents that are not text.
    #[must_use]
    pub fn with_bytes(self, path: impl Into<PathBuf>, bytes: impl Into<Vec<u8>>) -> Self {
        self.contents
            .lock()
            .expect("fs poisoned")
            .insert(path.into(), bytes.into());
        self
    }

    /// Gives a seeded file a modification time.
    ///
    /// Does nothing for a path holding no file, because there is nothing to
    /// stamp. Seed the file first.
    #[must_use]
    pub fn with_modified(self, path: impl AsRef<Path>, modified: SystemTime) -> Self {
        if let Some(stored) = self.contents.lock().expect("fs poisoned").files.get_mut(path.as_ref()) {
            stored.modified = Some(modified);
        }
        self
    }

    /// Seeds a symbolic link, storing its target exactly as given.
    #[must_use]
    pub fn with_link(self, path: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        self.contents
            .lock()
            .expect("fs poisoned")
            .link(path.into(), target.into());
        self
    }

    /// Seeds another name for an existing file.
    ///
    /// The two names report the same identity, matching a filesystem hardlink.
    /// This is primarily for testing readers that accept hardlinks while
    /// durable writers reject them.
    #[must_use]
    pub fn with_hard_link(self, existing: impl AsRef<Path>, link: impl Into<PathBuf>) -> Self {
        let mut contents = self.contents.lock().expect("fs poisoned");
        let stored = contents
            .files
            .get(existing.as_ref())
            .cloned()
            .expect("a hardlink target must already be a file");
        contents.put_file(link.into(), stored);
        drop(contents);
        self
    }

    /// Seeds a directory that holds nothing.
    ///
    /// Every other directory here exists because something is stored beneath it.
    /// An empty one has to be said out loud, and a resolver walking towards a
    /// name that does not exist yet needs the directory above it to.
    #[must_use]
    pub fn with_directory(self, path: impl Into<PathBuf>) -> Self {
        self.contents.lock().expect("fs poisoned").add_directory(path.into());
        self
    }

    /// Seeds a path the host refuses to open.
    ///
    /// Without this the branch every filesystem tool opens its failure path with is unreachable
    /// in a test, and the body it sends the model is the one nobody ever sees until a person
    /// hits it.
    ///
    /// Refused means what removing every permission bit means: the path can
    /// still be named, resolved and described, and only reading or writing its
    /// contents is denied. A tool that stats before it reads therefore fails
    /// where a real one does, on the read.
    #[must_use]
    pub fn with_refused(self, path: impl Into<PathBuf>) -> Self {
        self.contents.lock().expect("fs poisoned").refused.insert(path.into());
        self
    }

    /// Seeds the permission bits a file is filed under.
    ///
    /// A file seeded any other way carries [`FilePermissions::DEFAULT_FILE`],
    /// which makes every file here equally runnable and so makes a caller that
    /// carries an executable bit across a copy untestable.
    #[must_use]
    pub fn with_permissions(self, path: impl Into<PathBuf>, permissions: FilePermissions) -> Self {
        if let Some(stored) = self.contents.lock().expect("fs poisoned").files.get_mut(&path.into()) {
            stored.permissions = permissions;
        }
        self
    }

    /// The bits a stored file carries, to assert on what a copy took with it.
    #[must_use]
    pub fn permissions(&self, path: impl AsRef<Path>) -> Option<FilePermissions> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .files
            .get(path.as_ref())
            .map(|stored| stored.permissions)
    }

    /// Reads a file back synchronously, to assert on what a tool wrote.
    #[must_use]
    pub fn snapshot(&self, path: impl AsRef<Path>) -> Option<String> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .files
            .get(path.as_ref())
            .map(|stored| String::from_utf8_lossy(&stored.bytes).into_owned())
    }

    /// Every path currently present, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .files
            .keys()
            .cloned()
            .collect()
    }
}

#[async_trait]
impl FileSystem for MemoryFileSystem {
    /// Reads whatever the name lands on, links and `..` followed.
    ///
    /// The same resolution [`MemoryFileSystem::metadata`] does, because a real
    /// host resolves a name once for every operation rather than only for the
    /// ones that describe it. A double that answered `metadata` about the target
    /// and `read` about the literal string would make a caller that stats before
    /// it reads fail in a way no filesystem fails.
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        let landing = contents
            .resolve(path)
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        contents.permitted(&landing)?;
        contents
            .files
            .get(&landing)
            .map(|stored| stored.bytes.clone())
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))
    }

    async fn read_prefix_bounded(&self, path: &Path, limit: crate::FileReadLimit) -> Result<Vec<u8>, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        let landing = contents
            .resolve(path)
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        contents.permitted(&landing)?;
        contents
            .files
            .get(&landing)
            .map(|stored| stored.bytes[..stored.bytes.len().min(limit.get())].to_vec())
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))
    }

    async fn read_range_bounded(
        &self,
        path: &Path,
        offset: u64,
        limit: crate::FileReadLimit,
    ) -> Result<Vec<u8>, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        let landing = contents
            .resolve(path)
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        contents.permitted(&landing)?;
        let stored = contents.files.get(&landing).ok_or_else(|| {
            if contents.is_directory(&landing) {
                FsError::WrongKind(path.to_path_buf())
            } else {
                FsError::NotFound(path.to_path_buf())
            }
        })?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(stored.bytes.len());
        let end = start.saturating_add(limit.get()).min(stored.bytes.len());
        Ok(stored.bytes[start..end].to_vec())
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        contents.insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    async fn lock_private_file_mutation(
        &self,
        path: &Path,
        within: Duration,
    ) -> Result<crate::private_state::PrivateFileLock, crate::private_state::LockError> {
        use crate::private_state::{LeafName, PrivateStore};
        self.validate_private_file_mutation(path).await?;
        let dir = self
            .mutation_locks
            .lock()
            .expect("locks poisoned")
            .entry(path.parent().unwrap_or(Path::new("")).to_path_buf())
            .or_insert_with(crate::private_state::memory::MemoryPrivateDir::new)
            .clone();
        let clock = FixedClock::new();
        PrivateStore::new(dir)
            .lock(
                &LeafName::new(".trogonai-private-mutation.lock").expect("fixed leaf"),
                within,
                &clock,
                &FixedTimer::on(clock.clone()),
                &CancelToken::new(),
            )
            .await
    }

    async fn validate_private_file_mutation(&self, path: &Path) -> Result<(), crate::private_state::DurableError> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .validate_private_file_mutation(path)
    }

    async fn replace_private_file(&self, path: &Path, bytes: &[u8]) -> Result<(), crate::private_state::DurableError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        contents.validate_private_file_mutation(path)?;
        let inode = contents.allocate();
        contents.put_file(
            path.to_path_buf(),
            StoredFile {
                inode,
                bytes: bytes.to_vec(),
                permissions: FilePermissions::from_mode(0o600),
                modified: None,
            },
        );
        Ok(())
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        let landing = contents.resolve(path).ok_or_else(|| FsError::Other {
            path: path.to_path_buf(),
            message: "the link chain never ended".to_owned(),
        })?;
        if let Some(occupied) = landing
            .ancestors()
            .find(|ancestor| contents.files.contains_key(*ancestor))
        {
            return Err(FsError::WrongKind(occupied.to_path_buf()));
        }
        contents.add_directory(landing);
        Ok(())
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        let path = &contents
            .resolve(path)
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        if let Some(stored) = contents.files.get(path) {
            return Ok(Metadata {
                is_dir: false,
                is_file: true,
                len: stored.bytes.len() as u64,
                modified: stored.modified,
            });
        }
        // A directory exists here if anything is stored beneath it.
        if contents.is_directory(path) {
            return Ok(Metadata {
                is_dir: true,
                is_file: false,
                len: 0,
                modified: None,
            });
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    /// Follows every link, then confirms something is there.
    ///
    /// A path is a directory when something is stored beneath it, which is the
    /// rule [`MemoryFileSystem::metadata`] already applies. A link chain with no
    /// end reads as nothing being there, which is the answer a caller can act
    /// on.
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        let resolved = contents
            .resolve(path)
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))?;
        if contents.files.contains_key(&resolved) || contents.is_directory(&resolved) {
            return Ok(resolved);
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    /// What a seeded link says, or `None` for anything that is not one.
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        Ok(self
            .contents
            .lock()
            .expect("fs poisoned")
            .links
            .get(path)
            .map(|stored| stored.target.clone()))
    }

    /// A stored file keeps its number for as long as it is stored.
    ///
    /// Renaming a file does not make it a different file, an implied directory
    /// answers to the same number every time it is asked, and a link answers as
    /// the link rather than as whatever it names.
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.contents.lock().expect("fs poisoned").identity(path)
    }

    /// Every name one level down, links and empty directories included.
    ///
    /// A listing that sees only stored files cannot show a link or an empty
    /// directory, and those are the two answers a caller most needs a double to
    /// be able to give: one decides whether there is anything to follow, the
    /// other distinguishes a directory holding nothing from a path holding
    /// nothing.
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        if contents.files.contains_key(path) || contents.links.contains_key(path) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        if !contents.is_directory(path) {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        let mut children: Vec<PathBuf> = contents
            .names()
            .filter(|candidate| candidate.as_path() != path)
            .filter_map(|candidate| {
                let rest = candidate.strip_prefix(path).ok()?;
                let first = rest.components().next()?;
                Some(path.join(first))
            })
            .collect();
        children.sort();
        children.dedup();
        Ok(children)
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(path)?;
        if path.as_os_str().is_empty() {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        if contents.files.contains_key(path) || contents.links.contains_key(path) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        if !contents.is_directory(path) {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        let mut children = contents.children.0.get(path).into_iter().flat_map(|names| names.keys());
        let retained = children
            .by_ref()
            .take(limit.get())
            .map(|name| path.join(name))
            .collect();
        let coverage = if children.next().is_some() {
            DirectoryCoverage::Limited
        } else {
            DirectoryCoverage::Complete
        };
        Ok(DirectoryBatch::new(retained, coverage))
    }

    /// Carries the bits across, the way a host that models them does.
    ///
    /// Both names have to resolve to a stored file: a real host asks the
    /// operating system about each of them, and a double that quietly succeeded
    /// on a name holding nothing would let a caller believe an install was
    /// runnable when nothing was ever written.
    async fn copy_permissions(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(from)?;
        contents.permitted(to)?;
        let permissions = contents
            .files
            .get(from)
            .map(|stored| stored.permissions)
            .ok_or_else(|| FsError::NotFound(from.to_path_buf()))?;
        let stored = contents
            .files
            .get_mut(to)
            .ok_or_else(|| FsError::NotFound(to.to_path_buf()))?;
        stored.permissions = permissions;
        Ok(())
    }

    /// Moves the bytes and the inode together, as a real rename does.
    ///
    /// A directory moves with everything under it, keeping each entry's number,
    /// because that is the move a staged copy is committed with: the whole tree
    /// arrives under its new name at once or not at all.
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        if let Some(stored) = contents.take_file(from) {
            contents.put_file(to.to_path_buf(), stored);
            return Ok(());
        }
        if !contents.is_directory(from) {
            return Err(FsError::NotFound(from.to_path_buf()));
        }
        contents.rekey(from, to);
        Ok(())
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .take_file(path)
            .map(|_| ())
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))
    }

    /// Forgets a directory nothing is stored beneath.
    ///
    /// A directory exists here because something is under it or because it was
    /// created outright, and only the second kind can ever be empty. Refusing a
    /// directory that still holds a name is what makes this double able to say
    /// what a real host says when a caller aims a delete at a tree.
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        if contents.files.contains_key(path) || contents.links.contains_key(path) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        if !contents.is_directory(path) {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        let occupied = contents
            .names()
            .any(|candidate| candidate.as_path() != path && candidate.starts_with(path));
        if occupied {
            return Err(FsError::NotEmpty(path.to_path_buf()));
        }
        contents.remove_directory(path);
        Ok(())
    }
}

/// A path's components, innermost last, ready to be popped in order.
fn stack_of(path: &Path) -> Vec<OsString> {
    let mut names: Vec<OsString> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect();
    names.reverse();
    names
}

/// A directory in a [`MemoryFileSystem`], addressed by where it was opened.
///
/// A map cannot be swapped underneath a handle the way a real directory can, so
/// there is nothing here for a handle to pin, and this double does not pretend
/// otherwise. What it is honest about is the algebra the resolver depends on:
/// which names are directories, which are links, and what the links say.
#[derive(Debug, Clone)]
struct MemoryDirectory {
    contents: Arc<Mutex<Contents>>,
    path: PathBuf,
}

#[derive(Debug)]
struct MemoryOpenedRegularFile {
    contents: Arc<Mutex<Contents>>,
    inode: u64,
    bytes: Vec<u8>,
    modified: Option<SystemTime>,
}

#[async_trait]
impl OpenedRegularFile for MemoryOpenedRegularFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        Ok(Metadata {
            is_dir: false,
            is_file: true,
            len: self.bytes.len() as u64,
            modified: self.modified,
        })
    }

    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        if offset >= self.bytes.len() {
            return Ok(Vec::new());
        }
        Ok(self.bytes[offset..self.bytes.len().min(offset.saturating_add(limit))].to_vec())
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        let stored = contents
            .files
            .values()
            .find(|stored| stored.inode == self.inode)
            .ok_or_else(|| FsError::NotFound(PathBuf::from("<opened-file>")))?;
        let names = contents
            .files
            .values()
            .filter(|candidate| candidate.inode == self.inode)
            .count();
        Ok(EntryState {
            identity: FileIdentity {
                birth: trogonai_harness_types::FileBirth::Unreported,
                device: MEMORY_DEVICE,
                inode: self.inode,
                kind: FileKind::File,
            },
            size: stored.bytes.len() as u64,
            names: names as u64,
            permissions: stored.permissions,
        })
    }

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailable> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents
            .files
            .iter()
            .find_map(|(path, stored)| (stored.inode == self.inode).then(|| path.clone()))
            .filter(|path| path.is_absolute())
            .ok_or(HandlePathUnavailable)
    }
}

#[async_trait]
impl Directory for MemoryDirectory {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(self.clone()))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        let child = self.path.join(name);
        let contents = self.contents.lock().expect("fs poisoned");
        if contents.links.contains_key(&child) {
            return Ok(Child::SymLink);
        }
        if contents.files.contains_key(&child) {
            return Err(FsError::WrongKind(child));
        }
        if contents.is_directory(&child) {
            return Ok(Child::Directory(Box::new(Self {
                contents: Arc::clone(&self.contents),
                path: child,
            })));
        }
        Err(FsError::NotFound(child))
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .identity(&self.path.join(name))
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        let child = self.path.join(name);
        self.contents
            .lock()
            .expect("fs poisoned")
            .links
            .get(&child)
            .map(|stored| stored.target.clone())
            .ok_or(FsError::WrongKind(child))
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        let mut named: BTreeMap<String, FileKind> = BTreeMap::new();
        for stored in contents.names() {
            let Ok(relative) = stored.strip_prefix(&self.path) else {
                continue;
            };
            let Some(name) = relative
                .components()
                .next()
                .and_then(|component| component.as_os_str().to_str())
            else {
                continue;
            };
            let child = self.path.join(name);
            let kind = if contents.links.contains_key(&child) {
                FileKind::SymLink
            } else if contents.files.contains_key(&child) {
                FileKind::File
            } else {
                FileKind::Directory
            };
            named.insert(name.to_owned(), kind);
        }
        Ok(named
            .into_iter()
            .map(|(name, kind)| ChildEntry { name, kind })
            .collect())
    }

    async fn children_bounded(&self, limit: DirectoryEntryLimit) -> Result<crate::DirectoryChildrenBatch, FsError> {
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(&self.path)?;
        if !contents.is_directory(&self.path) {
            return Err(if contents.occupied(&self.path) {
                FsError::WrongKind(self.path.clone())
            } else {
                FsError::NotFound(self.path.clone())
            });
        }
        let mut names = contents
            .children
            .0
            .get(&self.path)
            .into_iter()
            .flat_map(|children| children.keys());
        let mut raw_retained = 0;
        let mut entries = Vec::new();
        for raw in names.by_ref().take(limit.get()) {
            raw_retained += 1;
            let Some(name) = raw.to_str() else {
                continue;
            };
            let path = self.path.join(name);
            let kind = if contents.links.contains_key(&path) {
                FileKind::SymLink
            } else if contents.files.contains_key(&path) {
                FileKind::File
            } else {
                FileKind::Directory
            };
            entries.push(ChildEntry {
                name: name.to_owned(),
                kind,
            });
        }
        let coverage = if names.next().is_some() {
            DirectoryCoverage::Limited
        } else {
            DirectoryCoverage::Complete
        };
        Ok(crate::DirectoryChildrenBatch::new(entries, raw_retained, coverage))
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        let child = self.path.join(name);
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(&child)?;
        if contents.links.contains_key(&child) || contents.is_directory(&child) {
            return Err(FsError::WrongKind(child));
        }
        let stored = contents
            .files
            .get(&child)
            .ok_or_else(|| FsError::NotFound(child.clone()))?;
        let mut bytes = stored.bytes.clone();
        bytes.truncate(limit);
        Ok(bytes)
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        final_symlink: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        let requested = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.path.join(path)
        };
        let contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(&requested)?;
        let file_name = requested
            .file_name()
            .ok_or_else(|| FsError::WrongKind(requested.clone()))?;
        let parent = requested.parent().unwrap_or(Path::new("/"));
        let resolved_parent = contents.resolve(parent).ok_or_else(|| FsError::Other {
            path: requested.clone(),
            message: "symbolic link loop".to_owned(),
        })?;
        let final_name = resolved_parent.join(file_name);
        if final_symlink == FinalSymlinkPolicy::NoFollow && contents.links.contains_key(&final_name) {
            return Err(FsError::WrongKind(requested));
        }
        let landing = contents.resolve(&final_name).ok_or_else(|| FsError::Other {
            path: requested.clone(),
            message: "symbolic link loop".to_owned(),
        })?;
        contents.permitted(&landing)?;
        if contents.is_directory(&landing) || contents.links.contains_key(&landing) {
            return Err(FsError::WrongKind(requested));
        }
        let stored = contents
            .files
            .get(&landing)
            .ok_or_else(|| FsError::NotFound(requested.clone()))?;
        let inode = stored.inode;
        let bytes = stored.bytes.clone();
        let modified = stored.modified;
        drop(contents);
        Ok(Box::new(MemoryOpenedRegularFile {
            contents: Arc::clone(&self.contents),
            inode,
            bytes,
            modified,
        }))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.contents.lock().expect("fs poisoned").identity(&self.path)
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.contents.lock().expect("fs poisoned").state(&self.path.join(name))
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        let child = self.path.join(name);
        let mut contents = self.contents.lock().expect("fs poisoned");
        if contents.occupied(&child) {
            return Err(FsError::AlreadyExists(child));
        }
        contents.add_directory(child);
        Ok(())
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        let child = self.path.join(name);
        let mut contents = self.contents.lock().expect("fs poisoned");
        if contents.files.contains_key(&child) || contents.links.contains_key(&child) {
            return Err(FsError::WrongKind(child));
        }
        if !contents.is_directory(&child) {
            return Err(FsError::NotFound(child));
        }
        let holds_a_name = contents
            .names()
            .any(|candidate| candidate.as_path() != child && candidate.starts_with(&child));
        if holds_a_name {
            return Err(FsError::NotEmpty(child));
        }
        contents.remove_directory(&child);
        Ok(())
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        let child = self.path.join(name);
        let mut contents = self.contents.lock().expect("fs poisoned");
        if contents.take_link(&child).is_some() || contents.take_file(&child).is_some() {
            return Ok(());
        }
        if contents.is_directory(&child) {
            return Err(FsError::WrongKind(child));
        }
        Err(FsError::NotFound(child))
    }

    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        let child = self.path.join(name);
        let mut contents = self.contents.lock().expect("fs poisoned");
        contents.permitted(&child)?;
        if contents.occupied(&child) {
            return Err(FsError::AlreadyExists(child));
        }
        let inode = contents.allocate();
        contents.put_file(
            child.clone(),
            StoredFile {
                inode,
                bytes: Vec::new(),
                permissions,
                modified: None,
            },
        );
        drop(contents);
        Ok(Box::new(MemoryStagedFile {
            contents: Arc::clone(&self.contents),
            path: child,
        }))
    }

    /// Moves the entry and its number together, replacing whatever was there.
    ///
    /// The same move [`FileSystem::rename`] makes, with both names taken as
    /// children of this handle rather than as whole paths.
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
        if !Arc::ptr_eq(&self.contents, &destination.contents) {
            return Err(FsError::Other {
                path: self.path.join(from),
                message: "directory capabilities came from different trees".to_owned(),
            });
        }
        let source = self.path.join(from);
        let destination = destination.path.join(to);
        let mut contents = self.contents.lock().expect("fs poisoned");
        if !replace && contents.occupied(&destination) {
            return Err(FsError::AlreadyExists(destination));
        }
        if let Some(stored) = contents.take_file(&source) {
            contents.put_file(destination, stored);
            return Ok(());
        }
        if let Some(stored) = contents.take_link(&source) {
            contents.put_link(destination, stored);
            return Ok(());
        }
        if contents.is_directory(&source) {
            contents.rekey(&source, &destination);
            return Ok(());
        }
        Err(FsError::NotFound(source))
    }
}

/// A file created in a [`MemoryFileSystem`] and not yet given its final name.
///
/// Addressed by where it was created, for the reason [`MemoryDirectory`] gives:
/// a map holds no inode a handle could keep hold of once the name stops pointing
/// at it. What the double does model is the case a commit actually guards
/// against, a writer reaching the staged name and changing what is there, since
/// writing through the name keeps the entry's number and the caller compares the
/// content it wrote against the content that is there.
#[derive(Debug)]
struct MemoryStagedFile {
    contents: Arc<Mutex<Contents>>,
    path: PathBuf,
}

#[async_trait]
impl StagedFile for MemoryStagedFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        let stored = contents
            .files
            .get_mut(&self.path)
            .ok_or_else(|| FsError::NotFound(self.path.clone()))?;
        stored.bytes.extend_from_slice(bytes);
        Ok(())
    }

    async fn set_permissions(&mut self, permissions: FilePermissions) -> Result<(), FsError> {
        let mut contents = self.contents.lock().expect("fs poisoned");
        let stored = contents
            .files
            .get_mut(&self.path)
            .ok_or_else(|| FsError::NotFound(self.path.clone()))?;
        stored.permissions = permissions;
        Ok(())
    }

    /// Nothing to make durable: a map is only ever as durable as the process.
    async fn sync(&mut self) -> Result<(), FsError> {
        Ok(())
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        self.contents.lock().expect("fs poisoned").state(&self.path)
    }

    async fn read_all(&self) -> Result<Vec<u8>, FsError> {
        self.contents
            .lock()
            .expect("fs poisoned")
            .files
            .get(&self.path)
            .map(|stored| stored.bytes.clone())
            .ok_or_else(|| FsError::NotFound(self.path.clone()))
    }
}

#[async_trait]
impl DirectoryTree for MemoryFileSystem {
    /// Hands out the root, which every filesystem has whether or not anything is
    /// stored under it.
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(MemoryDirectory {
            contents: Arc::clone(&self.contents),
            path: PathBuf::from("/"),
        }))
    }
}

/// A transport that refuses every request.
#[derive(Debug, Clone, Copy, Default)]
pub struct OfflineTransport;

#[async_trait]
impl HttpTransport for OfflineTransport {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        Err(HttpError::Transport {
            message: "offline host".into(),
            possibly_delivered: false,
        })
    }
}

/// One answer a scripted transport is holding for the next request.
#[derive(Debug, Clone)]
pub struct ScriptedReply {
    status: u16,
    headers: BTreeMap<String, String>,
    body: VecDeque<Bytes>,
    finish: ScriptedBodyFinish,
}

#[derive(Debug, Clone)]
enum ScriptedBodyFinish {
    Complete,
    CutOff,
    Fail(HttpError),
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Faults reached by a consumer, rather than faults merely queued in a script.
pub enum ScriptedFailure {
    /// The transport refused an actual request before returning a head.
    Request(HttpError),
    /// Reading the body reached its scripted error.
    Body(HttpError),
    /// Reading reached EOF without the rest of the expected document.
    CutOff,
    /// Reading exhausted the available chunks and waited for more bytes.
    PendingBody,
}

impl ScriptedReply {
    /// An answer carrying `status` and nothing else.
    #[must_use]
    pub fn new(status: u16) -> Self {
        Self {
            status,
            headers: BTreeMap::new(),
            body: VecDeque::new(),
            finish: ScriptedBodyFinish::Complete,
        }
    }

    /// An `application/json` answer carrying `body`.
    #[must_use]
    pub fn json(body: &str) -> Self {
        Self::new(200)
            .header("content-type", "application/json")
            .body(body.as_bytes())
    }

    /// Adds a response header, which a real host would have lowercased.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.to_ascii_lowercase(), value.to_owned());
        self
    }

    /// Replaces the body.
    #[must_use]
    pub fn body(mut self, body: &[u8]) -> Self {
        self.body = VecDeque::from([Bytes::copy_from_slice(body)]);
        self.finish = ScriptedBodyFinish::Complete;
        self
    }

    /// Delivers chunks separately, so consumers must handle event boundaries.
    #[must_use]
    pub fn chunks(mut self, chunks: impl IntoIterator<Item = Bytes>) -> Self {
        self.body = chunks.into_iter().collect();
        self
    }

    /// Ends after the configured bytes without a transport error.
    #[must_use]
    pub fn cut_off(mut self) -> Self {
        self.finish = ScriptedBodyFinish::CutOff;
        self
    }

    /// Fails only after the configured bytes have been read.
    #[must_use]
    pub fn failing_body(mut self, error: HttpError) -> Self {
        self.finish = ScriptedBodyFinish::Fail(error);
        self
    }

    /// Models delivery ambiguity when a connected peer drops the response.
    #[must_use]
    pub fn disconnected(self) -> Self {
        self.failing_body(HttpError::Transport {
            message: "scripted peer disconnected".into(),
            possibly_delivered: true,
        })
    }

    /// Never resolves another read after the configured bytes are exhausted.
    #[must_use]
    pub fn pending_body(mut self) -> Self {
        self.finish = ScriptedBodyFinish::Pending;
        self
    }
}

struct ScriptedBody {
    chunks: VecDeque<Bytes>,
    finish: Option<ScriptedBodyFinish>,
    failures: Arc<Mutex<Vec<ScriptedFailure>>>,
    pending: bool,
}

impl Stream for ScriptedBody {
    type Item = Result<Bytes, HttpError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(chunk) = self.chunks.pop_front() {
            return Poll::Ready(Some(Ok(chunk)));
        }
        if self.pending {
            return Poll::Pending;
        }
        let (failure, result) = match self.finish.take() {
            Some(ScriptedBodyFinish::CutOff) => (Some(ScriptedFailure::CutOff), Poll::Ready(None)),
            Some(ScriptedBodyFinish::Fail(error)) => (
                Some(ScriptedFailure::Body(error.clone())),
                Poll::Ready(Some(Err(error))),
            ),
            Some(ScriptedBodyFinish::Pending) => {
                self.pending = true;
                (Some(ScriptedFailure::PendingBody), Poll::Pending)
            }
            Some(ScriptedBodyFinish::Complete) | None => return Poll::Ready(None),
        };
        if let Some(failure) = failure {
            self.failures.lock().expect("scripted transport poisoned").push(failure);
        }
        result
    }
}

/// A transport that answers from a script instead of reaching the network.
///
/// What a request does is decided by what came back, so a test that scripts the
/// answers can say what an exchange does with a server it does not have. Every
/// request is kept, because for an exchange like OAuth what was *sent* is half
/// of what needs asserting: a secret in the wrong place is still a secret sent.
#[derive(Debug, Default)]
pub struct ScriptedTransport {
    replies: Mutex<VecDeque<Result<ScriptedReply, HttpError>>>,
    sent: Mutex<Vec<HttpRequest>>,
    failures: Arc<Mutex<Vec<ScriptedFailure>>>,
}

impl ScriptedTransport {
    /// A transport with an empty script, which refuses the first request.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `reply` to the end of the script.
    #[must_use]
    pub fn answering(self, reply: ScriptedReply) -> Self {
        self.push(Ok(reply));
        self
    }

    /// Adds a refusal to the end of the script.
    #[must_use]
    pub fn refusing(self, error: HttpError) -> Self {
        self.push(Err(error));
        self
    }

    /// The requests that have been sent, oldest first.
    #[must_use]
    pub fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().expect("scripted transport poisoned").clone()
    }

    /// How many answers are still unclaimed.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.replies.lock().expect("scripted transport poisoned").len()
    }

    /// Faults actually reached by sending or reading, in observation order.
    #[must_use]
    pub fn served_failures(&self) -> Vec<ScriptedFailure> {
        self.failures.lock().expect("scripted transport poisoned").clone()
    }

    /// Fails a test when an expected request never claimed its response.
    pub fn assert_consumed(&self) {
        assert_eq!(self.remaining(), 0, "unclaimed scripted transport replies");
    }

    fn push(&self, reply: Result<ScriptedReply, HttpError>) {
        self.replies
            .lock()
            .expect("scripted transport poisoned")
            .push_back(reply);
    }
}

#[async_trait]
impl HttpTransport for ScriptedTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sent.lock().expect("scripted transport poisoned").push(request);
        let next = self.replies.lock().expect("scripted transport poisoned").pop_front();
        let reply = next.ok_or_else(|| HttpError::Transport {
            message: "the script has no answer for this request".to_owned(),
            possibly_delivered: false,
        })?;
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                self.failures
                    .lock()
                    .expect("scripted transport poisoned")
                    .push(ScriptedFailure::Request(error.clone()));
                return Err(error);
            }
        };
        Ok(HttpResponse {
            status: reply.status,
            headers: reply.headers,
            body: Box::pin(ScriptedBody {
                chunks: reply.body,
                finish: Some(reply.finish),
                failures: Arc::clone(&self.failures),
                pending: false,
            }),
        })
    }
}

/// Parks every request whose body mentions one marker until it is opened.
///
/// A test that needs one call parked mid-flight on the network while its
/// siblings run holds that call's request here, and reads [`Self::held`] to
/// say whether it is still parked.
#[derive(Debug)]
pub struct RequestGate {
    marker: Bytes,
    state: Mutex<RequestGateState>,
}

#[derive(Debug, Default)]
struct RequestGateState {
    open: bool,
    held: usize,
    waiting: Vec<std::task::Waker>,
}

struct HeldRequest<'gate>(&'gate RequestGate);

impl Drop for HeldRequest<'_> {
    fn drop(&mut self) {
        self.0.lock().held -= 1;
    }
}

impl RequestGate {
    /// A closed gate holding every request whose body contains `marker`.
    #[must_use]
    pub fn holding(marker: &str) -> Arc<Self> {
        Arc::new(Self {
            marker: Bytes::copy_from_slice(marker.as_bytes()),
            state: Mutex::default(),
        })
    }

    /// How many held requests are parked here right now.
    #[must_use]
    pub fn held(&self) -> usize {
        self.lock().held
    }

    /// Lets every parked request, and every later one, through.
    pub fn open(&self) {
        let waiting = {
            let mut state = self.lock();
            state.open = true;
            std::mem::take(&mut state.waiting)
        };
        waiting.into_iter().for_each(std::task::Waker::wake);
    }

    /// Whether `request` is one this gate holds.
    #[must_use]
    pub fn holds(&self, request: &HttpRequest) -> bool {
        let marker = self.marker.as_ref();
        request
            .body
            .as_ref()
            .is_some_and(|body| body.windows(marker.len()).any(|window| window == marker))
    }

    /// Waits until the gate is open, counted in [`Self::held`] until then or
    /// until the waiting future is dropped.
    pub async fn pass(&self) {
        self.lock().held += 1;
        let _held = HeldRequest(self);
        std::future::poll_fn(|context| {
            let mut state = self.lock();
            if state.open {
                Poll::Ready(())
            } else {
                state.waiting.push(context.waker().clone());
                Poll::Pending
            }
        })
        .await;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RequestGateState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A transport whose requests pass a [`RequestGate`] before reaching `inner`.
#[derive(Debug, Clone)]
pub struct GatedTransport<T> {
    inner: T,
    gate: Arc<RequestGate>,
}

impl<T> GatedTransport<T> {
    /// `inner`, behind `gate`.
    #[must_use]
    pub const fn new(inner: T, gate: Arc<RequestGate>) -> Self {
        Self { inner, gate }
    }

    /// The transport behind the gate.
    #[must_use]
    pub const fn inner(&self) -> &T {
        &self.inner
    }
}

#[async_trait]
impl<T: HttpTransport> HttpTransport for GatedTransport<T> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        if self.gate.holds(&request) {
            self.gate.pass().await;
        }
        self.inner.send(request).await
    }
}

/// What one scripted run reports, in the order it reports it.
type ScriptedRun = VecDeque<Result<PipelineEvent, ProcessError>>;

/// A pipeline runner that answers from a script instead of running anything.
///
/// A direct run is decided by what its stages write and how they end, not by
/// which programs they were. A test that scripts those answers can say what a
/// run does with output it was never going to produce on the machine the test
/// happens to be on.
///
/// The script is a queue of runs rather than one run, because a caller that
/// falls back from one way of running a command to another starts two
/// pipelines and the second one is the interesting one. A start past the end of
/// the script answers with nothing at all.
#[derive(Debug, Clone, Default)]
pub struct ScriptedPipeline {
    script: Arc<Mutex<VecDeque<ScriptedRun>>>,
    started: Arc<Mutex<Vec<Vec<Command>>>>,
    fed: Arc<Mutex<Vec<Option<Vec<u8>>>>>,
}

impl ScriptedPipeline {
    /// A runner whose first run reports `events` in order and then ends.
    #[must_use]
    pub fn answering(events: Vec<PipelineEvent>) -> Self {
        let runner = Self::default();
        runner
            .script
            .lock()
            .expect("scripted pipeline poisoned")
            .push_back(events.into_iter().map(Ok).collect());
        runner
    }

    /// The same script, with its last run ending in a failure.
    #[must_use]
    pub fn then_failing(self, error: ProcessError) -> Self {
        self.script
            .lock()
            .expect("scripted pipeline poisoned")
            .back_mut()
            .expect("a failure belongs to a run that was scripted first")
            .push_back(Err(error));
        self
    }

    /// The same script, with another run after the ones already scripted.
    #[must_use]
    pub fn then_answering(self, events: Vec<PipelineEvent>) -> Self {
        self.script
            .lock()
            .expect("scripted pipeline poisoned")
            .push_back(events.into_iter().map(Ok).collect());
        self
    }

    /// The stages of every pipeline that has been started, in order.
    #[must_use]
    pub fn started(&self) -> Vec<Vec<Command>> {
        self.started.lock().expect("scripted pipeline poisoned").clone()
    }

    /// What every pipeline that has been started was fed, in order.
    #[must_use]
    pub fn fed(&self) -> Vec<Option<Vec<u8>>> {
        self.fed.lock().expect("scripted pipeline poisoned").clone()
    }
}

#[async_trait]
impl PipelineSpawn for ScriptedPipeline {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        self.started
            .lock()
            .expect("scripted pipeline poisoned")
            .push(pipeline.stages);
        self.fed
            .lock()
            .expect("scripted pipeline poisoned")
            .push(pipeline.input);
        let script = self
            .script
            .lock()
            .expect("scripted pipeline poisoned")
            .pop_front()
            .unwrap_or_default();
        Ok(Box::pin(Scripted(script)))
    }
}

/// The remainder of a script, handed out one answer per poll.
struct Scripted(VecDeque<Result<PipelineEvent, ProcessError>>);

impl Stream for Scripted {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.pop_front())
    }
}

/// A launcher that opens nothing and remembers what it was asked to open.
///
/// Here the seam is the host, so the double belongs beside the other doubles and serves every
/// caller that hands something to the platform.
#[derive(Debug)]
pub struct RecordingUrlOpener {
    outcome: LaunchOutcome,
    asked: Mutex<Vec<String>>,
}

impl RecordingUrlOpener {
    /// A launcher that answers every request the same way.
    #[must_use]
    pub fn new(outcome: LaunchOutcome) -> Self {
        Self {
            outcome,
            asked: Mutex::new(Vec::new()),
        }
    }

    /// What it has been handed, in order.
    #[must_use]
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("launcher poisoned").clone()
    }
}

#[async_trait]
impl UrlOpener for RecordingUrlOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        self.asked.lock().expect("launcher poisoned").push(target.to_owned());
        self.outcome
    }
}

/// A credential store that keeps what it is given in memory.
///
/// What was stored can be read back, so a test asserts on the value that
/// reached the store rather than only on the call having succeeded. Reads and
/// writes can each be made to fail, because the real store behind this one is a
/// keychain a person may have locked, and a caller has to answer for a refusal.
#[derive(Debug, Default)]
pub struct MemorySecretStore {
    disabled: bool,
    refuse_reads: bool,
    refuse_writes: bool,
    entries: Mutex<BTreeMap<String, String>>,
}

impl MemorySecretStore {
    /// A store holding nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same store, reporting that the host has credential storage off.
    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    /// The same store, failing every read.
    #[must_use]
    pub fn refusing_reads(mut self) -> Self {
        self.refuse_reads = true;
        self
    }

    /// The same store, failing every write.
    #[must_use]
    pub fn refusing_writes(mut self) -> Self {
        self.refuse_writes = true;
        self
    }

    /// The same store, already holding a credential.
    #[must_use]
    pub fn with(self, key: &str, value: &str) -> Self {
        self.put(key, value);
        self
    }

    /// What is stored under a key, if anything.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.entries.lock().expect("secret store poisoned").get(key).cloned()
    }

    fn put(&self, key: &str, value: &str) {
        self.entries
            .lock()
            .expect("secret store poisoned")
            .insert(key.to_owned(), value.to_owned());
    }
}

#[async_trait]
impl SecretStore for MemorySecretStore {
    fn backend_label(&self) -> &str {
        "memory"
    }

    fn is_disabled(&self) -> bool {
        self.disabled
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        if self.refuse_reads {
            return Err(SecretError::Unreadable);
        }
        Ok(self.get(key))
    }

    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError> {
        if self.refuse_writes {
            return Err(SecretError::WriteFailed("the store refuses writes".to_owned()));
        }
        self.put(key, value);
        Ok(())
    }

    async fn delete(&self, key: &str) -> Result<(), SecretError> {
        if self.refuse_writes {
            return Err(SecretError::WriteFailed("the store refuses writes".to_owned()));
        }
        self.entries.lock().expect("secret store poisoned").remove(key);
        Ok(())
    }
}

/// Assembles a host with in-memory everything and no network or subprocesses.
#[must_use]
pub fn memory_host(files: MemoryFileSystem) -> Host {
    memory_host_builder(files).build()
}

/// The same host, still open for the optional pieces a test wants to state.
///
/// Separate from [`memory_host`] so the common case stays one call. A test about
/// what the runtime reports of its surroundings has to set those surroundings, and they
/// are exactly the fields a built host will no longer accept.
#[must_use]
pub fn memory_host_builder(files: MemoryFileSystem) -> HostBuilder {
    let files = Arc::new(files);
    Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        Arc::clone(&files) as Arc<dyn FileSystem>,
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_directories(files)
}

/// What one scripted loopback socket was opened to answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opening {
    /// The port the caller pinned, or `None` when any port would do.
    pub port: Option<u16>,
    /// The path the socket answers a `GET` for.
    pub path: String,
    /// What it writes back to the browser.
    pub acknowledgement: String,
}

/// The state a scripted opener shares with the socket it hands out.
#[derive(Debug)]
struct ScriptedState {
    port: u16,
    targets: Mutex<VecDeque<Result<String, LoopbackError>>>,
    opened: Mutex<Vec<Opening>>,
}

/// A loopback socket that answers from a script instead of from a browser.
///
/// Waiting on a real socket means really opening one, and an authorization that
/// hangs for five minutes is not a thing to put in a test suite. What arrives is
/// scripted; what the socket was opened to answer is recorded, because a
/// callback path nobody would ever be redirected to is a bug the exchange cannot
/// see for itself.
#[derive(Debug)]
pub struct ScriptedLoopback {
    state: Arc<ScriptedState>,
}

impl ScriptedLoopback {
    /// A socket that will report itself listening on `port`.
    #[must_use]
    pub fn on_port(port: u16) -> Self {
        Self {
            state: Arc::new(ScriptedState {
                port,
                targets: Mutex::new(VecDeque::new()),
                opened: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Scripts the next redirect to arrive.
    #[must_use]
    pub fn answering(self, target: &str) -> Self {
        self.push(Ok(target.to_owned()));
        self
    }

    /// Scripts the next wait to end without a redirect.
    #[must_use]
    pub fn refusing(self, error: LoopbackError) -> Self {
        self.push(Err(error));
        self
    }

    /// What it has been opened to answer, in order.
    #[must_use]
    pub fn openings(&self) -> Vec<Opening> {
        self.state.opened.lock().expect("loopback poisoned").clone()
    }

    fn push(&self, target: Result<String, LoopbackError>) {
        self.state.targets.lock().expect("loopback poisoned").push_back(target);
    }
}

#[async_trait]
impl LoopbackOpener for ScriptedLoopback {
    async fn open(&self, path: &str, acknowledgement: &str) -> Result<Box<dyn Loopback>, LoopbackError> {
        self.open_at(None, path, acknowledgement).await
    }

    async fn open_at(
        &self,
        port: Option<u16>,
        path: &str,
        acknowledgement: &str,
    ) -> Result<Box<dyn Loopback>, LoopbackError> {
        self.state.opened.lock().expect("loopback poisoned").push(Opening {
            port,
            path: path.to_owned(),
            acknowledgement: acknowledgement.to_owned(),
        });
        Ok(Box::new(BoundLoopback {
            state: Arc::clone(&self.state),
        }))
    }
}

/// One socket handed out by a [`ScriptedLoopback`].
#[derive(Debug)]
struct BoundLoopback {
    state: Arc<ScriptedState>,
}

#[async_trait]
impl Loopback for BoundLoopback {
    fn port(&self) -> u16 {
        self.state.port
    }

    async fn catch(&self, _budget: Duration, cancel: &CancelToken) -> Result<String, LoopbackError> {
        if cancel.is_cancelled() {
            return Err(LoopbackError::Cancelled);
        }
        self.state
            .targets
            .lock()
            .expect("loopback poisoned")
            .pop_front()
            .unwrap_or(Err(LoopbackError::TimedOut))
    }
}

/// What a scripted child was told, and what became of it.
#[derive(Debug, Default)]
struct ChildRecord {
    written: Vec<Vec<u8>>,
    input_closed: bool,
    terminated: bool,
    reaped: bool,
    refuse_writes: bool,
}

/// A child that says what it was told to say and remembers what it was told.
///
/// The script is what the child writes back, one chunk per `saying`, and it
/// ends when the script runs out: a server whose output stream ends is a server
/// that closed its pipe, which is exactly the case a dispatcher has to survive.
#[derive(Debug, Clone, Default)]
pub struct ScriptedChild {
    record: Arc<Mutex<ChildRecord>>,
    script: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

impl ScriptedChild {
    /// A child with nothing to say.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same child, writing `chunk` back after everything already scripted.
    #[must_use]
    pub fn saying(self, chunk: impl Into<Vec<u8>>) -> Self {
        self.script
            .lock()
            .expect("scripted child poisoned")
            .push_back(chunk.into());
        self
    }

    /// The same child, failing every write to its standard input.
    #[must_use]
    pub fn refusing_writes(self) -> Self {
        self.record.lock().expect("scripted child poisoned").refuse_writes = true;
        self
    }

    /// Everything written to the child's standard input, in order.
    #[must_use]
    pub fn written(&self) -> Vec<Vec<u8>> {
        self.record.lock().expect("scripted child poisoned").written.clone()
    }

    /// Whether the child's standard input was closed.
    #[must_use]
    pub fn input_closed(&self) -> bool {
        self.record.lock().expect("scripted child poisoned").input_closed
    }

    /// Whether the child was told to end.
    #[must_use]
    pub fn terminated(&self) -> bool {
        self.record.lock().expect("scripted child poisoned").terminated
    }

    /// Whether the child was waited for.
    #[must_use]
    pub fn reaped(&self) -> bool {
        self.record.lock().expect("scripted child poisoned").reaped
    }
}

#[async_trait]
impl ProcessAttach for ScriptedChild {
    async fn attach(&self, _command: Command) -> Result<Attached, ProcessError> {
        Ok(Attached {
            process: Box::new(ScriptedHandle {
                record: Arc::clone(&self.record),
            }),
            output: Box::pin(ScriptedOutput {
                script: Arc::clone(&self.script),
            }),
        })
    }
}

/// The writing half of a [`ScriptedChild`].
#[derive(Debug)]
struct ScriptedHandle {
    record: Arc<Mutex<ChildRecord>>,
}

#[async_trait]
impl AttachedProcess for ScriptedHandle {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), ProcessError> {
        let mut record = self.record.lock().expect("scripted child poisoned");
        if record.refuse_writes {
            return Err(ProcessError::SpawnFailed(
                "the scripted child refuses writes".to_owned(),
            ));
        }
        if record.input_closed {
            return Err(ProcessError::SpawnFailed(
                "the scripted child's input is closed".to_owned(),
            ));
        }
        record.written.push(bytes.to_vec());
        Ok(())
    }

    async fn close_input(&mut self) {
        self.record.lock().expect("scripted child poisoned").input_closed = true;
    }

    async fn terminate(&mut self) {
        self.record.lock().expect("scripted child poisoned").terminated = true;
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        self.record.lock().expect("scripted child poisoned").reaped = true;
        Some(ExitStatus::Code(0))
    }
}

/// The reading half of a [`ScriptedChild`].
struct ScriptedOutput {
    script: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

impl Stream for ScriptedOutput {
    type Item = Result<Bytes, ProcessError>;

    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = self.script.lock().expect("scripted child poisoned").pop_front();
        Poll::Ready(next.map(|chunk| Ok(Bytes::from(chunk))))
    }
}

/// What a scripted terminal session was told, and what it said back.
#[derive(Debug, Default)]
struct TerminalRecord {
    written: Vec<Vec<u8>>,
    input_closed: bool,
    resized: Vec<TerminalSize>,
    signalled: Vec<TerminalSignal>,
    closed: Option<Duration>,
    events_taken: bool,
    ended: bool,
}

/// A terminal session that says what it was told to say and remembers what it
/// was told.
///
/// `trogonai-harness-host-native`'s real implementation is the one every production
/// caller runs against; this is the double a caller one layer up
/// (`trogonai-harness-terminal`) tests itself against, the same way [`ScriptedChild`]
/// stands in for a real attached process.
#[derive(Debug, Clone, Default)]
pub struct ScriptedTerminalHandle {
    record: Arc<Mutex<TerminalRecord>>,
    script: Arc<Mutex<VecDeque<Result<TerminalEvent, TerminalSessionError>>>>,
}

impl ScriptedTerminalHandle {
    /// A handle with nothing scripted, that reports the end of its events
    /// immediately.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same handle, reporting `event` after everything already scripted.
    #[must_use]
    pub fn saying(self, event: TerminalEvent) -> Self {
        self.script
            .lock()
            .expect("scripted terminal poisoned")
            .push_back(Ok(event));
        self
    }

    /// The same handle, ending its events in a failure rather than running
    /// out.
    #[must_use]
    pub fn then_failing(self, error: TerminalSessionError) -> Self {
        self.script
            .lock()
            .expect("scripted terminal poisoned")
            .push_back(Err(error));
        self
    }

    /// The same handle, refusing every write, resize, and signal from here
    /// on, as [`TerminalHandle::write`] and its siblings do once a session
    /// has ended.
    #[must_use]
    pub fn ended(self) -> Self {
        self.record.lock().expect("scripted terminal poisoned").ended = true;
        self
    }

    /// Everything written to the session's standard input, in order.
    #[must_use]
    pub fn written(&self) -> Vec<Vec<u8>> {
        self.record.lock().expect("scripted terminal poisoned").written.clone()
    }

    /// Whether terminal end-of-input was delivered.
    #[must_use]
    pub fn input_closed(&self) -> bool {
        self.record.lock().expect("scripted terminal poisoned").input_closed
    }

    /// Every size the session was resized to, in order.
    #[must_use]
    pub fn resized(&self) -> Vec<TerminalSize> {
        self.record.lock().expect("scripted terminal poisoned").resized.clone()
    }

    /// Every signal the session was sent, in order.
    #[must_use]
    pub fn signalled(&self) -> Vec<TerminalSignal> {
        self.record
            .lock()
            .expect("scripted terminal poisoned")
            .signalled
            .clone()
    }

    /// The grace period the session was closed with, if it was closed.
    #[must_use]
    pub fn closed(&self) -> Option<Duration> {
        self.record.lock().expect("scripted terminal poisoned").closed
    }
}

#[async_trait]
impl TerminalHandle for ScriptedTerminalHandle {
    fn events(&mut self) -> Option<TerminalEvents> {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        if record.events_taken {
            return None;
        }
        record.events_taken = true;
        Some(Box::pin(ScriptedTerminalEvents {
            script: Arc::clone(&self.script),
        }))
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), TerminalSessionError> {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.written.push(bytes.to_vec());
        Ok(())
    }

    async fn close_input(&self) -> Result<(), TerminalSessionError> {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.input_closed = true;
        Ok(())
    }

    async fn resize(&self, size: TerminalSize) -> Result<(), TerminalSessionError> {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.resized.push(size);
        Ok(())
    }

    async fn signal(&self, signal: TerminalSignal) -> Result<(), TerminalSessionError> {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.signalled.push(signal);
        Ok(())
    }

    async fn close(&self, grace: Duration) {
        let mut record = self.record.lock().expect("scripted terminal poisoned");
        record.closed = Some(grace);
        record.ended = true;
    }
}

/// The remainder of a [`ScriptedTerminalHandle`]'s script, handed out one
/// event per poll.
struct ScriptedTerminalEvents {
    script: Arc<Mutex<VecDeque<Result<TerminalEvent, TerminalSessionError>>>>,
}

impl Stream for ScriptedTerminalEvents {
    type Item = Result<TerminalEvent, TerminalSessionError>;

    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.script.lock().expect("scripted terminal poisoned").pop_front())
    }
}

/// A terminal seam that opens nothing real and hands out scripted handles.
///
/// Mirrors [`ScriptedPipeline`]: each call to [`TerminalSessions::open`] pops
/// the next scripted outcome, and every launch it was asked to open is kept
/// so a test can assert on what reached the seam, not only on what came back.
#[derive(Debug, Clone, Default)]
pub struct ScriptedTerminalSessions {
    script: Arc<Mutex<VecDeque<Result<ScriptedTerminalHandle, TerminalSessionError>>>>,
    opened: Arc<Mutex<Vec<TerminalLaunch>>>,
}

impl ScriptedTerminalSessions {
    /// A seam that refuses every open until told otherwise.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same seam, opening `handle` for the next call to
    /// [`TerminalSessions::open`].
    #[must_use]
    pub fn answering(self, handle: ScriptedTerminalHandle) -> Self {
        self.script
            .lock()
            .expect("scripted terminal poisoned")
            .push_back(Ok(handle));
        self
    }

    /// The same seam, refusing the next call to [`TerminalSessions::open`]
    /// with `error`.
    #[must_use]
    pub fn then_refusing(self, error: TerminalSessionError) -> Self {
        self.script
            .lock()
            .expect("scripted terminal poisoned")
            .push_back(Err(error));
        self
    }

    /// Every launch this seam was asked to open, in order.
    #[must_use]
    pub fn opened(&self) -> Vec<TerminalLaunch> {
        self.opened.lock().expect("scripted terminal poisoned").clone()
    }
}

#[async_trait]
impl TerminalSessions for ScriptedTerminalSessions {
    async fn open(&self, launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError> {
        self.opened.lock().expect("scripted terminal poisoned").push(launch);
        match self.script.lock().expect("scripted terminal poisoned").pop_front() {
            Some(Ok(handle)) => Ok(Box::new(handle)),
            Some(Err(error)) => Err(error),
            None => Err(TerminalSessionError::Unsupported),
        }
    }
}

#[cfg(test)]
#[path = "memory_prefix_tests.rs"]
mod prefix_tests;

#[cfg(test)]
#[path = "memory_range_tests.rs"]
mod range_tests;

#[cfg(test)]
#[path = "memory_children_bounds_tests.rs"]
mod children_bounds_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use futures_executor::block_on;
    use futures_util::{FutureExt, StreamExt};

    #[test]
    fn a_gated_request_waits_for_the_gate_and_others_pass_straight_through() {
        let gate = RequestGate::holding("slow");
        let transport = GatedTransport::new(
            Arc::new(
                ScriptedTransport::new()
                    .answering(ScriptedReply::new(200))
                    .answering(ScriptedReply::new(201)),
            ),
            Arc::clone(&gate),
        );
        let mut slow = Box::pin(transport.send(HttpRequest::post_json("https://x.test", "slow")));
        assert!((&mut slow).now_or_never().is_none());
        assert_eq!(gate.held(), 1);

        let fast = block_on(transport.send(HttpRequest::post_json("https://x.test", "fast")))
            .expect("an ungated request is answered");
        assert_eq!(fast.status, 200);
        assert_eq!(gate.held(), 1, "the gated request is still parked");

        gate.open();
        let slow = block_on(slow).expect("an opened gate lets the request through");
        assert_eq!(slow.status, 201);
        assert_eq!(gate.held(), 0);
    }

    #[test]
    fn a_dropped_gated_request_no_longer_counts_as_parked() {
        let gate = RequestGate::holding("slow");
        let transport = GatedTransport::new(Arc::new(ScriptedTransport::new()), Arc::clone(&gate));
        let mut slow = Box::pin(transport.send(HttpRequest::post_json("https://x.test", "slow")));
        assert!((&mut slow).now_or_never().is_none());
        assert_eq!(gate.held(), 1);
        drop(slow);
        assert_eq!(gate.held(), 0);
    }

    #[test]
    fn scripted_stream_failures_are_observed_only_when_the_consumer_reaches_them() {
        block_on(async {
            let transport = ScriptedTransport::new()
                .answering(ScriptedReply::new(200).disconnected())
                .answering(
                    ScriptedReply::new(200)
                        .chunks([Bytes::from_static(b"first"), Bytes::from_static(b"second")])
                        .failing_body(HttpError::Timeout),
                );
            drop(
                transport
                    .send(HttpRequest::get("https://example.test/unread"))
                    .await
                    .unwrap(),
            );
            assert!(transport.served_failures().is_empty());
            let mut response = transport
                .send(HttpRequest::get("https://example.test/stream"))
                .await
                .unwrap();
            assert_eq!(response.body.next().await.unwrap().unwrap(), "first");
            assert_eq!(response.body.next().await.unwrap().unwrap(), "second");
            assert!(transport.served_failures().is_empty());
            assert_eq!(response.body.next().await, Some(Err(HttpError::Timeout)));
            assert!(response.body.next().await.is_none());
            assert_eq!(
                transport.served_failures(),
                vec![ScriptedFailure::Body(HttpError::Timeout)]
            );
            assert_eq!(transport.sent().len(), 2);
            transport.assert_consumed();
        });
    }

    #[test]
    fn scripted_pending_cut_and_disconnected_bodies_have_distinct_evidence() {
        block_on(async {
            let transport = ScriptedTransport::new()
                .answering(ScriptedReply::new(200).body(b"partial").cut_off())
                .answering(ScriptedReply::new(200).pending_body())
                .answering(ScriptedReply::new(200).disconnected())
                .refusing(HttpError::Timeout);
            let mut cut = transport
                .send(HttpRequest::get("https://example.test/cut"))
                .await
                .unwrap();
            assert_eq!(cut.body.next().await.unwrap().unwrap(), "partial");
            assert!(cut.body.next().await.is_none());
            let mut pending = transport
                .send(HttpRequest::get("https://example.test/pending"))
                .await
                .unwrap();
            assert!(pending.body.next().now_or_never().is_none());
            assert!(pending.body.next().now_or_never().is_none());
            drop(pending);
            let mut disconnected = transport
                .send(HttpRequest::get("https://example.test/disconnected"))
                .await
                .unwrap();
            let error = disconnected.body.next().await.unwrap().unwrap_err();
            assert!(!error.is_retry_safe());
            assert_eq!(
                transport
                    .send(HttpRequest::get("https://example.test/refused"))
                    .await
                    .unwrap_err(),
                HttpError::Timeout
            );
            assert_eq!(
                transport.served_failures(),
                vec![
                    ScriptedFailure::CutOff,
                    ScriptedFailure::PendingBody,
                    ScriptedFailure::Body(error),
                    ScriptedFailure::Request(HttpError::Timeout),
                ]
            );
            transport.assert_consumed();
        });
    }

    #[test]
    #[should_panic(expected = "unclaimed scripted transport replies")]
    fn script_consumption_assertion_detects_an_unexercised_reply() {
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200))
            .assert_consumed();
    }

    #[test]
    fn directories_are_implied_by_their_contents() {
        let fs = MemoryFileSystem::new().with_file("/w/src/a.rs", "fn a() {}");
        let host = memory_host(fs);
        let files = host.files();
        block_on(async {
            let meta = files.metadata(Path::new("/w/src")).await.expect("dir exists");
            assert!(meta.is_dir, "a path with children beneath it reads as a directory");
            let children = files.read_dir(Path::new("/w/src")).await.expect("listing");
            assert_eq!(children, vec![PathBuf::from("/w/src/a.rs")]);
        });
    }

    #[test]
    fn a_host_that_cannot_stop_reading_still_answers_within_the_bound() {
        let files = MemoryFileSystem::new().with_file("/w/a.txt", "abcdefgh");
        block_on(async {
            assert_eq!(
                files.read_prefix(Path::new("/w/a.txt"), 3).await.expect("readable"),
                b"abc",
                "the default reads the file whole, but nobody past it can tell"
            );
            assert!(
                files.read_prefix(Path::new("/w/missing.txt"), 3).await.is_err(),
                "the bound does not turn a missing file into an empty one"
            );
        });
    }

    #[test]
    fn a_window_into_a_file_starts_where_it_was_asked_to_and_ends_where_it_ran_out() {
        let files = MemoryFileSystem::new().with_file("/w/a.txt", "abcdefgh");
        block_on(async {
            assert_eq!(
                files.read_range(Path::new("/w/a.txt"), 2, 3).await.expect("readable"),
                b"cde"
            );
            assert_eq!(
                files.read_range(Path::new("/w/a.txt"), 6, 100).await.expect("readable"),
                b"gh",
                "a window reaching past the end is short rather than refused"
            );
            assert!(
                files
                    .read_range(Path::new("/w/a.txt"), 99, 4)
                    .await
                    .expect("readable")
                    .is_empty(),
                "arriving at the end reads the same whichever way it was reached"
            );
            assert!(
                files.read_range(Path::new("/w/missing.txt"), 0, 4).await.is_err(),
                "an offset does not turn a missing file into an empty one"
            );
        });
    }

    #[test]
    fn a_link_reads_as_a_link_and_resolves_to_what_it_names() {
        let files = MemoryFileSystem::new()
            .with_file("/w/real.txt", "hello")
            .with_link("/w/link.txt", "real.txt");
        block_on(async {
            assert_eq!(
                files.read_link(Path::new("/w/link.txt")).await.expect("readable"),
                Some(PathBuf::from("real.txt"))
            );
            assert_eq!(
                files
                    .entry_identity(Path::new("/w/link.txt"))
                    .await
                    .expect("it is there")
                    .kind,
                FileKind::SymLink
            );
            assert_eq!(
                files.canonicalize(Path::new("/w/link.txt")).await.expect("resolvable"),
                PathBuf::from("/w/real.txt")
            );
        });
    }

    #[test]
    fn a_read_only_regular_file_accepts_hardlinks_and_holds_the_opened_bytes() {
        let files = MemoryFileSystem::new()
            .with_file("/w/target", "old")
            .with_hard_link("/w/target", "/w/alias");
        block_on(async {
            let root = files.root().await.expect("root opens");
            let opened = root
                .open_read_only_regular(Path::new("/w/target"), FinalSymlinkPolicy::NoFollow)
                .await
                .expect("a hardlinked regular file remains readable");

            files
                .write(Path::new("/w/target"), b"new")
                .await
                .expect("the name can change after the open");

            assert_eq!(opened.read_prefix(64).await.expect("held open"), b"old");
            assert_eq!(
                opened.path_evidence().await.expect("one name remains"),
                PathBuf::from("/w/alias")
            );
        });
    }

    #[test]
    fn final_symlink_policy_controls_only_the_link_at_the_file_name() {
        let files = MemoryFileSystem::new()
            .with_file("/w/real/target", "metadata")
            .with_link("/w/via", "real")
            .with_link("/w/real/link", "target");
        block_on(async {
            let root = files.root().await.expect("root opens");
            assert!(matches!(
                root.open_read_only_regular(Path::new("/w/via/link"), FinalSymlinkPolicy::NoFollow,)
                    .await,
                Err(FsError::WrongKind(_))
            ));

            let followed = root
                .open_read_only_regular(Path::new("/w/via/link"), FinalSymlinkPolicy::Follow)
                .await
                .expect("the caller explicitly chose to follow the final link");
            assert_eq!(followed.read_prefix(64).await.expect("regular file"), b"metadata");
            assert_eq!(
                followed.path_evidence().await.expect("absolute evidence"),
                PathBuf::from("/w/real/target")
            );
        });
    }

    #[test]
    fn a_deleted_open_file_has_no_path_evidence() {
        let files = MemoryFileSystem::new().with_file("/w/target", "metadata");
        block_on(async {
            let root = files.root().await.expect("root opens");
            let opened = root
                .open_read_only_regular(Path::new("/w/target"), FinalSymlinkPolicy::NoFollow)
                .await
                .expect("the file is there");
            files
                .remove(Path::new("/w/target"))
                .await
                .expect("the name is removable");

            assert_eq!(opened.path_evidence().await, Err(HandlePathUnavailable));
            assert_eq!(
                opened.read_prefix(64).await.expect("the descriptor is held"),
                b"metadata"
            );
        });
    }

    #[test]
    fn a_link_that_leads_back_to_itself_is_refused_rather_than_chased_forever() {
        let files = MemoryFileSystem::new().with_link("/w/a", "b").with_link("/w/b", "a");
        block_on(async {
            assert!(matches!(
                files.canonicalize(Path::new("/w/a")).await,
                Err(FsError::NotFound(_))
            ));
        });
    }

    #[test]
    fn a_directory_created_outright_exists_with_nothing_in_it() {
        let files = MemoryFileSystem::new().with_directory("/w/empty");
        block_on(async {
            assert!(files.metadata(Path::new("/w/empty")).await.expect("it is there").is_dir);
            let tree: &dyn DirectoryTree = &files;
            let root = tree.root().await.expect("root opens");
            let w = match root.open_child("w").await.expect("opens") {
                Child::Directory(w) => w,
                Child::SymLink => panic!("not a link"),
            };
            assert!(matches!(
                w.open_child("empty").await.expect("opens"),
                Child::Directory(_)
            ));
        });
    }

    #[test]
    fn a_renamed_directory_takes_everything_under_it_along() {
        let files = MemoryFileSystem::new()
            .with_file("/w/staged/SKILL.md", "front")
            .with_file("/w/staged/deep/notes.md", "detail");
        block_on(async {
            files
                .create_dir_all(Path::new("/w/staged/empty"))
                .await
                .expect("makeable");
            let before = files
                .entry_identity(Path::new("/w/staged/SKILL.md"))
                .await
                .expect("it is there");

            files
                .rename(Path::new("/w/staged"), Path::new("/w/live"))
                .await
                .expect("movable");

            assert!(files.metadata(Path::new("/w/staged")).await.is_err());
            assert_eq!(
                files
                    .read(Path::new("/w/live/deep/notes.md"))
                    .await
                    .expect("moved with the rest"),
                b"detail"
            );
            assert!(
                files
                    .metadata(Path::new("/w/live/empty"))
                    .await
                    .expect("a directory holding nothing still moved")
                    .is_dir
            );
            assert_eq!(
                before,
                files
                    .entry_identity(Path::new("/w/live/SKILL.md"))
                    .await
                    .expect("it is there under the new name"),
                "a rename gives a tree another name, not another identity"
            );
        });
    }

    #[test]
    fn a_renamed_file_is_still_the_same_file() {
        let files = MemoryFileSystem::new().with_file("/w/before.txt", "hello");
        block_on(async {
            let before = files
                .entry_identity(Path::new("/w/before.txt"))
                .await
                .expect("it is there");
            files
                .rename(Path::new("/w/before.txt"), Path::new("/w/after.txt"))
                .await
                .expect("movable");
            let after = files
                .entry_identity(Path::new("/w/after.txt"))
                .await
                .expect("it is there under the new name");
            assert_eq!(
                before, after,
                "a rename gives a file another name, not another identity"
            );
        });
    }

    #[test]
    fn two_files_holding_the_same_bytes_are_still_two_files() {
        let files = MemoryFileSystem::new()
            .with_file("/w/one.txt", "same")
            .with_file("/w/two.txt", "same");
        block_on(async {
            let one = files
                .entry_identity(Path::new("/w/one.txt"))
                .await
                .expect("it is there");
            let two = files
                .entry_identity(Path::new("/w/two.txt"))
                .await
                .expect("it is there");
            assert_ne!(one, two);
        });
    }

    #[test]
    fn a_file_replaced_in_place_keeps_the_identity_its_name_had() {
        let files = MemoryFileSystem::new().with_file("/w/note.txt", "first");
        block_on(async {
            let before = files
                .entry_identity(Path::new("/w/note.txt"))
                .await
                .expect("it is there");
            files
                .write(Path::new("/w/note.txt"), b"second")
                .await
                .expect("writable");
            assert_eq!(
                before,
                files
                    .entry_identity(Path::new("/w/note.txt"))
                    .await
                    .expect("still there"),
                "overwriting a file is not replacing it"
            );
        });
    }

    #[test]
    fn a_directory_answers_to_the_same_number_every_time_it_is_asked() {
        let files = MemoryFileSystem::new().with_file("/w/src/a.rs", "fn a() {}");
        block_on(async {
            let first = files
                .entry_identity(Path::new("/w/src"))
                .await
                .expect("implied by its contents");
            assert_eq!(first.kind, FileKind::Directory);
            assert_eq!(
                first,
                files.entry_identity(Path::new("/w/src")).await.expect("still implied")
            );
            assert_ne!(
                first,
                files.entry_identity(Path::new("/w")).await.expect("implied too"),
                "a parent is not its child"
            );
        });
    }

    #[test]
    fn nothing_that_is_not_there_has_an_identity() {
        let files = MemoryFileSystem::new();
        assert!(matches!(
            block_on(files.entry_identity(Path::new("/w/absent.txt"))),
            Err(FsError::NotFound(_))
        ));
    }

    #[test]
    fn writes_are_readable_back() {
        let fs = MemoryFileSystem::new();
        let host = memory_host(fs.clone());
        block_on(async {
            host.files()
                .write(Path::new("/w/out.txt"), b"hello")
                .await
                .expect("write");
        });
        assert_eq!(fs.snapshot("/w/out.txt").as_deref(), Some("hello"));
    }

    #[test]
    fn missing_files_report_not_found() {
        let host = memory_host(MemoryFileSystem::new());
        block_on(async {
            let error = host.files().read(Path::new("/nope")).await.expect_err("absent");
            assert!(matches!(error, FsError::NotFound(_)));
        });
    }

    #[test]
    fn a_refused_path_can_still_be_found_and_described_but_not_opened() {
        let files = MemoryFileSystem::new()
            .with_file("/w/locked.txt", "secret\n")
            .with_file("/w/locked/inside.txt", "x\n")
            .with_refused("/w/locked.txt")
            .with_refused("/w/locked");
        let host = memory_host(files);
        block_on(async {
            let fs = host.files();

            assert_eq!(
                fs.canonicalize(Path::new("/w/locked.txt"))
                    .await
                    .expect("a name is still a name"),
                Path::new("/w/locked.txt")
            );
            assert_eq!(
                fs.metadata(Path::new("/w/locked.txt"))
                    .await
                    .expect("a stat still answers")
                    .len,
                7
            );

            assert!(matches!(
                fs.read(Path::new("/w/locked.txt")).await,
                Err(FsError::PermissionDenied(_))
            ));
            assert!(matches!(
                fs.read_prefix(Path::new("/w/locked.txt"), 4).await,
                Err(FsError::PermissionDenied(_))
            ));
            assert!(matches!(
                fs.write(Path::new("/w/locked.txt"), b"x").await,
                Err(FsError::PermissionDenied(_))
            ));
            assert!(matches!(
                fs.read_dir(Path::new("/w/locked")).await,
                Err(FsError::PermissionDenied(_))
            ));
        });
    }

    /// Opens the one directory a staging test needs, by walking to it.
    async fn directory_of(files: &MemoryFileSystem, names: &[&str]) -> Box<dyn Directory> {
        let tree: &dyn DirectoryTree = files;
        let mut dir = tree.root().await.expect("root opens");
        for name in names {
            dir = match dir.open_child(name).await.expect("opens") {
                Child::Directory(next) => next,
                Child::SymLink => panic!("{name} is a link"),
            };
        }
        dir
    }

    #[test]
    fn a_staged_file_is_created_under_a_name_nothing_else_holds() {
        let files = MemoryFileSystem::new().with_file("/w/taken.txt", "hello");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            assert!(matches!(
                dir.create_child_file("taken.txt", FilePermissions::DEFAULT_FILE).await,
                Err(FsError::AlreadyExists(_))
            ));
            let staged = dir
                .create_child_file("free.txt", FilePermissions::DEFAULT_FILE)
                .await
                .expect("the name is free");
            assert_eq!(staged.read_all().await.expect("readable"), Vec::<u8>::new());
        });
    }

    #[test]
    fn what_a_staged_file_reads_back_is_what_was_written_to_it() {
        let files = MemoryFileSystem::new().with_directory("/w");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            let mut staged = dir
                .create_child_file("stage", FilePermissions::DEFAULT_FILE)
                .await
                .expect("the name is free");
            staged.write_all(b"first ").await.expect("writable");
            staged.write_all(b"second").await.expect("writable");
            staged.sync().await.expect("syncable");

            assert_eq!(staged.read_all().await.expect("readable"), b"first second");
            let state = staged.state().await.expect("describable");
            assert_eq!(state.size, 12);
            assert_eq!(state.names, 1);
            assert_eq!(state.permissions, FilePermissions::DEFAULT_FILE);
        });
    }

    /// The case a commit guards against: someone else writes to the staging
    /// name between the write and the check.
    #[test]
    fn a_staged_file_reads_back_what_someone_else_put_under_its_name() {
        let files = MemoryFileSystem::new().with_directory("/w");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            let mut staged = dir
                .create_child_file("stage", FilePermissions::DEFAULT_FILE)
                .await
                .expect("the name is free");
            staged.write_all(b"mine").await.expect("writable");

            files.write(Path::new("/w/stage"), b"theirs").await.expect("writable");

            assert_eq!(staged.read_all().await.expect("readable"), b"theirs");
        });
    }

    #[test]
    fn a_staged_file_keeps_the_bits_it_was_last_given() {
        let files = MemoryFileSystem::new().with_directory("/w");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            let mut staged = dir
                .create_child_file("stage", FilePermissions::from_mode(0o600))
                .await
                .expect("the name is free");
            assert_eq!(
                staged.state().await.expect("describable").permissions,
                FilePermissions::from_mode(0o600)
            );

            staged
                .set_permissions(FilePermissions::from_mode(0o640))
                .await
                .expect("settable");
            assert_eq!(
                dir.child_state("stage").await.expect("it is there").permissions,
                FilePermissions::from_mode(0o640)
            );
        });
    }

    #[test]
    fn a_child_rename_moves_the_entry_without_making_it_another_entry() {
        let files = MemoryFileSystem::new()
            .with_file("/w/before", "hello")
            .with_file("/w/after", "goodbye");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            let before = dir.child_identity("before").await.expect("it is there");

            dir.rename_child("before", "after").await.expect("movable");

            assert_eq!(files.snapshot("/w/after"), Some("hello".to_owned()));
            assert_eq!(
                dir.child_identity("after").await.expect("it is there"),
                before,
                "a rename gives an entry another name, not another identity"
            );
            assert!(matches!(dir.child_identity("before").await, Err(FsError::NotFound(_))));
        });
    }

    #[test]
    fn a_directory_is_created_only_where_nothing_answers_yet() {
        let files = MemoryFileSystem::new().with_file("/w/taken", "hello");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            dir.create_child_dir("fresh").await.expect("nothing is there");
            assert!(matches!(
                dir.create_child_dir("fresh").await,
                Err(FsError::AlreadyExists(_))
            ));
            assert!(matches!(
                dir.create_child_dir("taken").await,
                Err(FsError::AlreadyExists(_))
            ));
        });
    }

    #[test]
    fn a_directory_that_still_holds_a_name_is_not_removed() {
        let files = MemoryFileSystem::new()
            .with_directory("/w/empty")
            .with_file("/w/full/inner.txt", "hello");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            assert!(matches!(dir.remove_child_dir("full").await, Err(FsError::NotEmpty(_))));
            dir.remove_child_dir("empty").await.expect("nothing is in it");
            assert!(matches!(dir.child_identity("empty").await, Err(FsError::NotFound(_))));
        });
    }

    #[test]
    fn removing_a_child_file_leaves_a_directory_of_the_same_name_alone() {
        let files = MemoryFileSystem::new()
            .with_file("/w/file", "hello")
            .with_file("/w/dir/inner", "hello");
        block_on(async {
            let dir = directory_of(&files, &["w"]).await;
            assert!(matches!(dir.remove_child_file("dir").await, Err(FsError::WrongKind(_))));
            dir.remove_child_file("file").await.expect("it is there");
            assert!(matches!(dir.remove_child_file("file").await, Err(FsError::NotFound(_))));
        });
    }

    #[test]
    fn a_scripted_terminal_hands_out_its_events_once_and_none_again() {
        let mut handle = ScriptedTerminalHandle::new().saying(TerminalEvent::Output(b"hi".to_vec()));
        let mut first = handle.events().expect("nothing has read the events yet");
        assert!(
            handle.events().is_none(),
            "a second reader would only see what the first one left"
        );
        let events: Vec<_> = block_on(async {
            let mut items = Vec::new();
            while let Some(item) = std::future::poll_fn(|cx| first.as_mut().poll_next(cx)).await {
                items.push(item);
            }
            items
        });
        assert_eq!(events, vec![Ok(TerminalEvent::Output(b"hi".to_vec()))]);
    }

    #[test]
    fn a_scripted_terminal_remembers_what_it_was_written_resized_and_signalled() {
        let handle = ScriptedTerminalHandle::new();
        block_on(async {
            handle.write(b"ls\n").await.expect("not yet ended");
            handle.resize(TerminalSize::new(40, 100)).await.expect("not yet ended");
            handle.signal(TerminalSignal::Interrupt).await.expect("not yet ended");
            handle.close(Duration::from_millis(50)).await;
        });
        assert_eq!(handle.written(), vec![b"ls\n".to_vec()]);
        assert_eq!(handle.resized(), vec![TerminalSize::new(40, 100)]);
        assert_eq!(handle.signalled(), vec![TerminalSignal::Interrupt]);
        assert_eq!(handle.closed(), Some(Duration::from_millis(50)));
    }

    #[test]
    fn a_terminal_that_has_ended_refuses_writes_resizes_and_signals() {
        let handle = ScriptedTerminalHandle::new().ended();
        block_on(async {
            assert_eq!(handle.write(b"ls\n").await, Err(TerminalSessionError::Ended));
            assert_eq!(
                handle.resize(TerminalSize::new(24, 80)).await,
                Err(TerminalSessionError::Ended)
            );
            assert_eq!(
                handle.signal(TerminalSignal::Kill).await,
                Err(TerminalSessionError::Ended)
            );
        });
    }

    #[test]
    fn scripted_terminal_sessions_hands_out_scripted_opens_in_order_and_remembers_the_launches() {
        let sessions = ScriptedTerminalSessions::new()
            .answering(ScriptedTerminalHandle::new())
            .then_refusing(TerminalSessionError::Refused("no more ptys".to_owned()));
        let launch = TerminalLaunch::bare(Command::new("bash"), TerminalSize::new(24, 80));
        block_on(async {
            sessions
                .open(launch.clone())
                .await
                .expect("the first open was scripted to succeed");
            assert_eq!(
                sessions.open(launch.clone()).await.err(),
                Some(TerminalSessionError::Refused("no more ptys".to_owned()))
            );
        });
        assert_eq!(sessions.opened().len(), 2);
    }
}
