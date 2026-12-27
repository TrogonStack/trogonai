//! An in-memory host.
//!
//! Every effect is observable and nothing touches the real machine, so core
//! crates can be tested without a filesystem, a network, or a clock. WASM
//! embedders that keep state on the JS side can use the same pieces.

pub use crate::fixed_clock::FixedClock;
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

use crate::private_state::{DurableError, PrivateStore};
use crate::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalSessionError, TerminalSessions,
    TerminalSignal, TerminalSize,
};
use crate::{
    Attached, AttachedProcess, CancelToken, Capabilities, Child, ChildEntry, Clock, Command, Directory, DirectoryBatch,
    DirectoryCoverage, DirectoryEntryLimit, DirectoryTree, Entropy, EntryState, ExecutablePathError, ExitStatus,
    FilePermissions, FileSystem, FinalSymlinkPolicy, FsError, HandlePathUnavailableError, Host, HostBuilder, HttpError,
    HttpRequest, HttpResponse, HttpTransport, LaunchOutcome, Loopback, LoopbackError, LoopbackOpener, Metadata,
    NoSecretStore, NoUrlOpener, OpenedRegularFile, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn,
    ProcessAttach, ProcessError, RunningExecutable, SecretError, SecretStore, StagedFile, Timer, UrlOpener,
};

mod constants;
use constants::{DIRECTORY_CHECK, MAX_LINK_HOPS, MEMORY_DEVICE, MUTATION_LOCK, PARENT_NAME};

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

/// Why a walk through the map did not reach a name, or could not create one.
#[derive(Debug, Clone, Copy)]
enum WalkError {
    /// The link chain never ended.
    Endless,
    /// The walk had to go through a directory that is not there.
    Missing,
    /// The walk had to go through a file.
    NotADirectory,
    /// Something already answers to the name being created.
    Occupied,
}

impl WalkError {
    /// The error for the name the caller asked about, with a chain that never
    /// ends reading as nothing being there.
    fn at(self, path: &Path) -> FsError {
        match self {
            Self::Endless | Self::Missing => FsError::NotFound(path.to_path_buf()),
            Self::NotADirectory => FsError::WrongKind(path.to_path_buf()),
            Self::Occupied => FsError::AlreadyExists(path.to_path_buf()),
        }
    }

    /// As [`WalkError::at`], with a chain that never ends reported as `endless`.
    fn or_endless(self, path: &Path, endless: &str) -> FsError {
        match self {
            Self::Endless => FsError::Other {
                path: path.to_path_buf(),
                message: endless.to_owned(),
            },
            Self::Missing | Self::NotADirectory | Self::Occupied => self.at(path),
        }
    }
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
                        #[expect(
                            clippy::expect_used,
                            reason = "a count is bounded by the paths held in memory, so it cannot overflow"
                        )]
                        let more = count.checked_add(1).expect("a child count fits in memory");
                        *count = more;
                    })
                    .or_insert(NonZeroUsize::MIN);
            }
            child = parent;
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "every path removed was added when it was stored, so its names are indexed"
    )]
    fn remove(&mut self, path: &Path) {
        let mut child = path;
        while let Some(parent) = child.parent() {
            if let Some(name) = child.file_name() {
                let children = self.0.get_mut(parent).expect("stored names are indexed");
                let count = children.get_mut(name).expect("stored child is indexed");
                match NonZeroUsize::new(count.get() - 1) {
                    Some(fewer) => *count = fewer,
                    None => {
                        children.remove(name);
                    }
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
    /// Every directory, made outright or implied by a name stored beneath it,
    /// so that one stays when the last name in it is taken out.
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
        if path.file_name().is_some_and(|name| name == MUTATION_LOCK.as_str())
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
        self.add_parents(&path);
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
        self.add_parents(&path);
        if self.links.insert(path.clone(), stored).is_none() {
            self.children.add(&path);
        }
    }

    fn take_link(&mut self, path: &Path) -> Option<StoredLink> {
        let stored = self.links.remove(path)?;
        self.children.remove(path);
        Some(stored)
    }

    fn add_parents(&mut self, path: &Path) {
        if let Some(parent) = path.parent() {
            self.add_directory(parent);
        }
    }

    /// Records a directory and every one above it not recorded already.
    fn add_directory(&mut self, path: &Path) {
        for directory in path.ancestors() {
            if directory.as_os_str().is_empty() || !self.created.insert(directory.to_path_buf()) {
                break;
            }
            self.children.add(directory);
        }
    }

    fn remove_directory(&mut self, path: &Path) {
        self.directories.remove(path);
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

    /// The file standing where `path` needs a directory, or at `path` itself.
    fn file_along<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.ancestors().find(|part| self.files.contains_key(*part))
    }

    fn directory_inode(&mut self, path: &Path) -> u64 {
        if let Some(inode) = self.directories.get(path) {
            return *inode;
        }
        let inode = self.allocate();
        self.directories.insert(path.to_path_buf(), inode);
        inode
    }

    /// Where the directory a handle opened is now, or `NotFound` once it is gone.
    fn held(&self, inode: u64) -> Result<PathBuf, FsError> {
        self.directories
            .iter()
            .find_map(|(path, held)| (*held == inode).then(|| path.clone()))
            .ok_or_else(|| FsError::NotFound(PathBuf::from("<directory>")))
    }

    /// Where a name lands once every link along it has been followed.
    ///
    /// `..` is applied to the directory the walk has reached, which after a
    /// link is the directory the link led to, as a real host applies it. Folding
    /// it lexically first would let `/w/link/../x` name a different file here
    /// than on disk. For the same reason a `..` has to step up out of a
    /// directory that is there, and so does a name reached through a link: a
    /// link to nothing is not something a real host walks through, or creates
    /// on the way.
    ///
    /// A missing name spelled outright with no `..` after it resolves fine;
    /// whether anything is at the far end is a separate question, and the
    /// callers that care ask it afterwards.
    fn resolve(&self, path: &Path) -> Result<PathBuf, WalkError> {
        self.walk(path, FinalSymlinkPolicy::Follow)
    }

    /// [`Contents::resolve`], with a link named last either followed or kept.
    fn walk(&self, path: &Path, final_symlink: FinalSymlinkPolicy) -> Result<PathBuf, WalkError> {
        let mut hops = 0_usize;
        let mut walked = PathBuf::from("/");
        let mut pending = stack_of(path);

        while let Some(name) = pending.pop() {
            if name == PARENT_NAME {
                self.require_directory(&walked)?;
                walked.pop();
                continue;
            }
            if name == DIRECTORY_CHECK {
                self.require_directory(&walked)?;
                continue;
            }
            let candidate = walked.join(&name);
            let kept = pending.is_empty() && final_symlink == FinalSymlinkPolicy::NoFollow;
            let Some(stored) = self.links.get(&candidate).filter(|_| !kept) else {
                walked = candidate;
                continue;
            };

            hops += 1;
            if hops > MAX_LINK_HOPS {
                return Err(WalkError::Endless);
            }
            if stored.target.is_absolute() {
                walked = PathBuf::from("/");
            }
            // Names still to come need the link to lead to a directory, and
            // every name of its target but the last has to be one.
            for name in stack_of(&stored.target) {
                if !pending.is_empty() {
                    pending.push(OsString::from(DIRECTORY_CHECK));
                }
                pending.push(name);
            }
        }

        Ok(walked)
    }

    /// Refuses a walk that has to go through something other than a directory.
    fn require_directory(&self, path: &Path) -> Result<(), WalkError> {
        if self.file_along(path).is_some() {
            return Err(WalkError::NotADirectory);
        }
        // The root is there even in a map holding nothing.
        if path.parent().is_some() && !self.is_directory(path) {
            return Err(WalkError::Missing);
        }
        Ok(())
    }

    /// Refuses to store a name under something other than a directory.
    ///
    /// A relative name has no working directory here to be checked against.
    fn require_parent(&self, path: &Path) -> Result<(), WalkError> {
        match path.parent() {
            Some(parent) if path.is_absolute() => self.require_directory(parent),
            _ => Ok(()),
        }
    }

    /// Where a name's directory lands once every link along it is followed,
    /// joined with the name itself, unfollowed: the entry `lstat` and
    /// `readlink` describe on a real host.
    ///
    /// A relative name is left as it is spelled, since resolving starts from
    /// the root.
    fn resolve_parent(&self, path: &Path) -> Result<PathBuf, WalkError> {
        if !path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        self.walk(path, FinalSymlinkPolicy::NoFollow)
    }

    /// Creates one directory as `mkdir` does: links above the name are followed
    /// and the name itself is not, so a link of any kind is already there.
    fn make_directory(&mut self, path: &Path) -> Result<(), WalkError> {
        let entry = self.walk(path, FinalSymlinkPolicy::NoFollow)?;
        let Some(parent) = entry.parent() else {
            return Err(WalkError::Occupied);
        };
        if self.occupied(&entry) {
            return Err(WalkError::Occupied);
        }
        self.require_directory(parent)?;
        self.add_directory(&entry);
        Ok(())
    }

    /// Whether the name, links followed, is a directory.
    fn leads_to_directory(&self, path: &Path) -> bool {
        self.resolve(path)
            .is_ok_and(|landing| self.require_directory(&landing).is_ok())
    }

    /// The calls [`std::fs::create_dir_all`] makes, in its order, so that a name
    /// is refused where a real host refuses it and what was created on the way
    /// there stays.
    fn make_directories(&mut self, path: &Path) -> Result<(), WalkError> {
        if path.as_os_str().is_empty() {
            return Ok(());
        }
        match self.make_directory(path) {
            Ok(()) => return Ok(()),
            Err(WalkError::Missing) => {}
            Err(_) if self.leads_to_directory(path) => return Ok(()),
            Err(error) => return Err(error),
        }
        if let Some(parent) = path.parent() {
            self.make_directories(parent)?;
        }
        match self.make_directory(path) {
            Err(error) if !self.leads_to_directory(path) => Err(error),
            _ => Ok(()),
        }
    }

    /// The directory a listing of `path` reads, links followed as a real
    /// host follows them, or why there is none.
    fn listed_directory(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.permitted(path)?;
        let landing = if path.is_absolute() {
            self.resolve(path).map_err(|error| error.at(path))?
        } else {
            path.to_path_buf()
        };
        self.permitted(&landing)?;
        if self.files.contains_key(&landing) || self.links.contains_key(&landing) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        if !self.is_directory(&landing) {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        Ok(landing)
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
                self.add_directory(&target);
            }
        }
    }

    /// Whether any name is stored beneath this one.
    fn holds_names(&self, directory: &Path) -> bool {
        self.children.0.contains_key(directory)
    }

    /// Refuses a name a handle would store in a directory that has been removed,
    /// as a host refuses it through the descriptor.
    fn require_held_parent(&self, name: &Path) -> Result<(), FsError> {
        self.require_parent(name)
            .map_err(|_| FsError::NotFound(name.to_path_buf()))
    }

    /// Moves an entry that is there onto another name as `rename(2)` does.
    ///
    /// Both names have the links above them followed already, and the new one's
    /// directory is there. A refusal is reported at `blamed`.
    fn move_entry(&mut self, from: &Path, to: &Path, blamed: &Path) -> Result<(), FsError> {
        if from == to {
            return Ok(());
        }
        if self.is_directory(from) {
            if to.starts_with(from) {
                return Err(FsError::Other {
                    path: blamed.to_path_buf(),
                    message: "a directory cannot be moved inside itself".to_owned(),
                });
            }
            if self.files.contains_key(to) || self.links.contains_key(to) {
                return Err(FsError::WrongKind(blamed.to_path_buf()));
            }
            if self.holds_names(to) {
                return Err(FsError::NotEmpty(blamed.to_path_buf()));
            }
            self.remove_directory(to);
            self.rekey(from, to);
            return Ok(());
        }
        if self.is_directory(to) {
            return Err(FsError::WrongKind(blamed.to_path_buf()));
        }
        self.take_file(to);
        self.take_link(to);
        if let Some(stored) = self.take_file(from) {
            self.put_file(to.to_path_buf(), stored);
        } else if let Some(stored) = self.take_link(from) {
            self.put_link(to.to_path_buf(), stored);
        }
        Ok(())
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
        crate::lock(&self.contents).insert(path.into(), contents.as_ref().as_bytes().to_vec());
        self
    }

    /// Seeds a file from raw bytes, for contents that are not text.
    #[must_use]
    pub fn with_bytes(self, path: impl Into<PathBuf>, bytes: impl Into<Vec<u8>>) -> Self {
        crate::lock(&self.contents).insert(path.into(), bytes.into());
        self
    }

    /// Gives a seeded file a modification time.
    ///
    /// Does nothing for a path holding no file, because there is nothing to
    /// stamp. Seed the file first.
    #[must_use]
    pub fn with_modified(self, path: impl AsRef<Path>, modified: SystemTime) -> Self {
        if let Some(stored) = crate::lock(&self.contents).files.get_mut(path.as_ref()) {
            stored.modified = Some(modified);
        }
        self
    }

    /// Seeds a symbolic link, storing its target exactly as given.
    #[must_use]
    pub fn with_link(self, path: impl Into<PathBuf>, target: impl Into<PathBuf>) -> Self {
        crate::lock(&self.contents).link(path.into(), target.into());
        self
    }

    /// Seeds another name for an existing file.
    ///
    /// The two names report the same identity, matching a filesystem hardlink.
    /// This is primarily for testing readers that accept hardlinks while
    /// durable writers reject them.
    ///
    /// # Panics
    ///
    /// When nothing is stored at `existing` yet.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "linking to a file that was never seeded is the caller's own mistake"
    )]
    pub fn with_hard_link(self, existing: impl AsRef<Path>, link: impl Into<PathBuf>) -> Self {
        let mut contents = crate::lock(&self.contents);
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
    /// Storing a name records the directories above it. An empty one has to be
    /// said out loud, and a resolver walking towards a
    /// name that does not exist yet needs the directory above it to.
    #[must_use]
    pub fn with_directory(self, path: impl Into<PathBuf>) -> Self {
        crate::lock(&self.contents).add_directory(&path.into());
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
        crate::lock(&self.contents).refused.insert(path.into());
        self
    }

    /// Seeds the permission bits a file is filed under.
    ///
    /// A file seeded any other way carries [`FilePermissions::DEFAULT_FILE`],
    /// which makes every file here equally runnable and so makes a caller that
    /// carries an executable bit across a copy untestable.
    #[must_use]
    pub fn with_permissions(self, path: impl Into<PathBuf>, permissions: FilePermissions) -> Self {
        if let Some(stored) = crate::lock(&self.contents).files.get_mut(&path.into()) {
            stored.permissions = permissions;
        }
        self
    }

    /// The bits a stored file carries, to assert on what a copy took with it.
    #[must_use]
    pub fn permissions(&self, path: impl AsRef<Path>) -> Option<FilePermissions> {
        crate::lock(&self.contents)
            .files
            .get(path.as_ref())
            .map(|stored| stored.permissions)
    }

    /// Reads a file back synchronously, to assert on what a tool wrote.
    #[must_use]
    pub fn snapshot(&self, path: impl AsRef<Path>) -> Option<String> {
        crate::lock(&self.contents)
            .files
            .get(path.as_ref())
            .map(|stored| String::from_utf8_lossy(&stored.bytes).into_owned())
    }

    /// Every path currently present, sorted.
    #[must_use]
    pub fn paths(&self) -> Vec<PathBuf> {
        crate::lock(&self.contents).files.keys().cloned().collect()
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
        let contents = crate::lock(&self.contents);
        contents.permitted(path)?;
        let landing = contents.resolve(path).map_err(|error| error.at(path))?;
        contents.permitted(&landing)?;
        contents
            .files
            .get(&landing)
            .map(|stored| stored.bytes.clone())
            .ok_or_else(|| FsError::NotFound(path.to_path_buf()))
    }

    async fn read_prefix_bounded(&self, path: &Path, limit: crate::FileReadLimit) -> Result<Vec<u8>, FsError> {
        let contents = crate::lock(&self.contents);
        contents.permitted(path)?;
        let landing = contents.resolve(path).map_err(|error| error.at(path))?;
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
        let contents = crate::lock(&self.contents);
        contents.permitted(path)?;
        let landing = contents.resolve(path).map_err(|error| error.at(path))?;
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

    /// Writes where the name lands, links and `..` followed as a real host
    /// follows them: a write through a link changes the file it names, and one
    /// through a dangling link creates that file.
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        contents.permitted(path)?;
        let landing = if path.is_absolute() {
            contents.resolve(path).map_err(|error| error.at(path))?
        } else {
            path.to_path_buf()
        };
        contents.permitted(&landing)?;
        contents.require_parent(&landing).map_err(|error| error.at(path))?;
        if contents.is_directory(&landing) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        contents.insert(landing, bytes.to_vec());
        Ok(())
    }

    async fn lock_private_file_mutation(
        &self,
        path: &Path,
        within: Duration,
    ) -> Result<crate::private_state::PrivateFileLock, crate::private_state::LockError> {
        self.validate_private_file_mutation(path).await?;
        let dir = crate::lock(&self.mutation_locks)
            .entry(path.parent().unwrap_or(Path::new("")).to_path_buf())
            .or_insert_with(crate::private_state::memory::MemoryPrivateDir::new)
            .clone();
        let clock = FixedClock::new();
        PrivateStore::new(dir)
            .lock(
                &MUTATION_LOCK,
                within,
                &clock,
                &FixedTimer::on(clock.clone()),
                &CancelToken::new(),
            )
            .await
    }

    async fn validate_private_file_mutation(&self, path: &Path) -> Result<(), crate::private_state::DurableError> {
        crate::lock(&self.contents).validate_private_file_mutation(path)
    }

    async fn replace_private_file(&self, path: &Path, bytes: &[u8]) -> Result<(), crate::private_state::DurableError> {
        let mut contents = crate::lock(&self.contents);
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
        crate::lock(&self.contents)
            .make_directories(path)
            .map_err(|error| error.or_endless(path, "the link chain never ended"))
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        let contents = crate::lock(&self.contents);
        let path = &contents.resolve(path).map_err(|error| error.at(path))?;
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
        let contents = crate::lock(&self.contents);
        let resolved = contents.resolve(path).map_err(|error| error.at(path))?;
        if contents.files.contains_key(&resolved) || contents.is_directory(&resolved) {
            return Ok(resolved);
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    /// What a seeded link says, or `None` for anything that is not one.
    ///
    /// Links in the directories above the name are followed, as a real host
    /// follows them; only the last name is asked about as it stands.
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        let contents = crate::lock(&self.contents);
        let Ok(entry) = contents.resolve_parent(path) else {
            return Ok(None);
        };
        Ok(contents.links.get(&entry).map(|stored| stored.target.clone()))
    }

    /// A stored file keeps its number for as long as it is stored.
    ///
    /// Renaming a file does not make it a different file, an implied directory
    /// answers to the same number every time it is asked, and a link answers as
    /// the link rather than as whatever it names. Links in the directories
    /// above the name are followed, as a real host follows them.
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        let mut contents = crate::lock(&self.contents);
        let entry = contents
            .resolve_parent(path)
            .map_err(|error| error.or_endless(path, "the link chain never ended"))?;
        contents
            .identity(&entry)
            .map_err(|_| FsError::NotFound(path.to_path_buf()))
    }

    /// Every name one level down, links and empty directories included.
    ///
    /// A listing that sees only stored files cannot show a link or an empty
    /// directory, and those are the two answers a caller most needs a double to
    /// be able to give: one decides whether there is anything to follow, the
    /// other distinguishes a directory holding nothing from a path holding
    /// nothing. A link to a directory, or a name under one, lists what the
    /// link leads to, spelled under the name asked for, as a real host lists
    /// it.
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        let contents = crate::lock(&self.contents);
        let landing = contents.listed_directory(path)?;
        let mut children: Vec<PathBuf> = contents
            .names()
            .filter(|candidate| candidate.as_path() != landing)
            .filter_map(|candidate| {
                let rest = candidate.strip_prefix(&landing).ok()?;
                let first = rest.components().next()?;
                Some(path.join(first))
            })
            .collect();
        children.sort();
        children.dedup();
        Ok(children)
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        let contents = crate::lock(&self.contents);
        if path.as_os_str().is_empty() {
            contents.permitted(path)?;
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        let landing = contents.listed_directory(path)?;
        let mut children = contents
            .children
            .0
            .get(&landing)
            .into_iter()
            .flat_map(|names| names.keys());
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
        let mut contents = crate::lock(&self.contents);
        contents.permitted(from)?;
        contents.permitted(to)?;
        let source = contents.resolve(from).map_err(|error| error.at(from))?;
        let destination = contents.resolve(to).map_err(|error| error.at(to))?;
        contents.permitted(&source)?;
        contents.permitted(&destination)?;
        let permissions = contents
            .files
            .get(&source)
            .map(|stored| stored.permissions)
            .ok_or_else(|| FsError::NotFound(from.to_path_buf()))?;
        let stored = contents
            .files
            .get_mut(&destination)
            .ok_or_else(|| FsError::NotFound(to.to_path_buf()))?;
        stored.permissions = permissions;
        Ok(())
    }

    /// Moves the bytes and the inode together, as a real rename does.
    ///
    /// A directory moves with everything under it, keeping each entry's number,
    /// because that is the move a staged copy is committed with: the whole tree
    /// arrives under its new name at once or not at all.
    ///
    /// Links in the directories above either name are followed, as a real host
    /// follows them; a link named last is moved as the link, not as what it
    /// names.
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let source = contents.resolve_parent(from).map_err(|error| error.at(from))?;
        let destination = contents.resolve_parent(to).map_err(|error| error.at(to))?;
        contents.require_parent(&destination).map_err(|error| error.at(to))?;
        if !contents.occupied(&source) {
            return Err(FsError::NotFound(from.to_path_buf()));
        }
        contents.move_entry(&source, &destination, from)
    }

    /// Removes the named file or link, with the links above it followed.
    ///
    /// A link named last is unlinked and what it leads to is left alone.
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let entry = contents.resolve_parent(path).map_err(|error| error.at(path))?;
        if contents.take_link(&entry).is_some() || contents.take_file(&entry).is_some() {
            return Ok(());
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    /// Forgets a directory nothing is stored beneath.
    ///
    /// Refusing a
    /// directory that still holds a name is what makes this double able to say
    /// what a real host says when a caller aims a delete at a tree.
    ///
    /// Links in the directories above the name are followed, as a real host
    /// follows them; the last name is the one removed, never what it links to.
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let entry = contents.resolve_parent(path).map_err(|error| error.at(path))?;
        if contents.files.contains_key(&entry) || contents.links.contains_key(&entry) {
            return Err(FsError::WrongKind(path.to_path_buf()));
        }
        if !contents.is_directory(&entry) {
            return Err(FsError::NotFound(path.to_path_buf()));
        }
        if contents.holds_names(&entry) {
            return Err(FsError::NotEmpty(path.to_path_buf()));
        }
        contents.remove_directory(&entry);
        Ok(())
    }
}

/// A path's components, innermost last, ready to be popped in order.
///
/// A step up is kept, spelled [`PARENT_NAME`], because where it lands depends on
/// what the walk has reached by then.
fn stack_of(path: &Path) -> Vec<OsString> {
    let mut names: Vec<OsString> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some(OsString::from(PARENT_NAME)),
            _ => None,
        })
        .collect();
    names.reverse();
    names
}

/// A directory in a [`MemoryFileSystem`], held by the number it was given when
/// it was opened.
///
/// The number stays with the directory when it is renamed and is dropped when it
/// is removed, so a handle follows the directory it opened as a descriptor does:
/// it keeps working under the new name after a rename. The path is looked up from
/// the number at each call. A directory removed under a handle lives on as a real
/// one kept open does, even if another is made at the old name: it lists as empty,
/// and everything else answers `NotFound`, so nothing can be stored in it.
#[derive(Debug, Clone)]
struct MemoryDirectory {
    contents: Arc<Mutex<Contents>>,
    inode: u64,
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
        let contents = crate::lock(&self.contents);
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

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        let contents = crate::lock(&self.contents);
        contents
            .files
            .iter()
            .find_map(|(path, stored)| (stored.inode == self.inode).then(|| path.clone()))
            .filter(|path| path.is_absolute())
            .ok_or(HandlePathUnavailableError)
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
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        if contents.links.contains_key(&child) {
            return Ok(Child::SymLink);
        }
        if contents.files.contains_key(&child) {
            return Err(FsError::WrongKind(child));
        }
        if contents.is_directory(&child) {
            let inode = contents.directory_inode(&child);
            return Ok(Child::Directory(Box::new(Self {
                contents: Arc::clone(&self.contents),
                inode,
            })));
        }
        Err(FsError::NotFound(child))
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        contents.identity(&child)
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        let contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        contents
            .links
            .get(&child)
            .map(|stored| stored.target.clone())
            .ok_or(FsError::WrongKind(child))
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        let contents = crate::lock(&self.contents);
        // A removed directory lives on, empty, while a handle holds it.
        let Ok(dir) = contents.held(self.inode) else {
            return Ok(Vec::new());
        };
        let mut named: BTreeMap<String, FileKind> = BTreeMap::new();
        for stored in contents.names() {
            let Ok(relative) = stored.strip_prefix(&dir) else {
                continue;
            };
            let Some(name) = relative
                .components()
                .next()
                .and_then(|component| component.as_os_str().to_str())
            else {
                continue;
            };
            let child = dir.join(name);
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
        let contents = crate::lock(&self.contents);
        // A removed directory lives on, empty, while a handle holds it.
        let Ok(dir) = contents.held(self.inode) else {
            return Ok(crate::DirectoryChildrenBatch::new(
                Vec::new(),
                0,
                DirectoryCoverage::Complete,
            ));
        };
        contents.permitted(&dir)?;
        if !contents.is_directory(&dir) {
            return Err(if contents.occupied(&dir) {
                FsError::WrongKind(dir.clone())
            } else {
                FsError::NotFound(dir.clone())
            });
        }
        let mut names = contents
            .children
            .0
            .get(&dir)
            .into_iter()
            .flat_map(|children| children.keys());
        let mut raw_retained = 0;
        let mut entries = Vec::new();
        for raw in names.by_ref().take(limit.get()) {
            raw_retained += 1;
            let Some(name) = raw.to_str() else {
                continue;
            };
            let path = dir.join(name);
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
        let contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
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
            crate::lock(&self.contents).held(self.inode)?.join(path)
        };
        let contents = crate::lock(&self.contents);
        contents.permitted(&requested)?;
        let file_name = requested
            .file_name()
            .ok_or_else(|| FsError::WrongKind(requested.clone()))?;
        let parent = requested.parent().unwrap_or(Path::new("/"));
        let resolved_parent = contents
            .resolve(parent)
            .map_err(|error| error.or_endless(&requested, "symbolic link loop"))?;
        let final_name = resolved_parent.join(file_name);
        if final_symlink == FinalSymlinkPolicy::NoFollow && contents.links.contains_key(&final_name) {
            return Err(FsError::WrongKind(requested));
        }
        let landing = contents
            .resolve(&final_name)
            .map_err(|error| error.or_endless(&requested, "symbolic link loop"))?;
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
        let mut contents = crate::lock(&self.contents);
        let dir = contents.held(self.inode)?;
        contents.identity(&dir)
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        contents.state(&child)
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        contents.require_held_parent(&child)?;
        if contents.occupied(&child) {
            return Err(FsError::AlreadyExists(child));
        }
        contents.add_directory(&child);
        Ok(())
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        if contents.files.contains_key(&child) || contents.links.contains_key(&child) {
            return Err(FsError::WrongKind(child));
        }
        if !contents.is_directory(&child) {
            return Err(FsError::NotFound(child));
        }
        if contents.holds_names(&child) {
            return Err(FsError::NotEmpty(child));
        }
        contents.remove_directory(&child);
        Ok(())
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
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
        let mut contents = crate::lock(&self.contents);
        let child = contents.held(self.inode)?.join(name);
        contents.permitted(&child)?;
        contents.require_held_parent(&child)?;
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
                path: PathBuf::from(from),
                message: "directory capabilities came from different hosts".to_owned(),
            })?;
        if !Arc::ptr_eq(&self.contents, &destination.contents) {
            return Err(FsError::Other {
                path: PathBuf::from(from),
                message: "directory capabilities came from different trees".to_owned(),
            });
        }
        let mut contents = crate::lock(&self.contents);
        let source = contents.held(self.inode)?.join(from);
        let target = contents.held(destination.inode)?.join(to);
        contents.require_held_parent(&target)?;
        if !contents.occupied(&source) {
            return Err(FsError::NotFound(source));
        }
        if !replace && contents.occupied(&target) {
            return Err(FsError::AlreadyExists(target));
        }
        contents.move_entry(&source, &target, &target)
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
        let mut contents = crate::lock(&self.contents);
        let stored = contents
            .files
            .get_mut(&self.path)
            .ok_or_else(|| FsError::NotFound(self.path.clone()))?;
        stored.bytes.extend_from_slice(bytes);
        Ok(())
    }

    async fn set_permissions(&mut self, permissions: FilePermissions) -> Result<(), FsError> {
        let mut contents = crate::lock(&self.contents);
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
        crate::lock(&self.contents).state(&self.path)
    }

    async fn read_all(&self) -> Result<Vec<u8>, FsError> {
        crate::lock(&self.contents)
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
        let inode = crate::lock(&self.contents).directory_inode(Path::new("/"));
        Ok(Box::new(MemoryDirectory {
            contents: Arc::clone(&self.contents),
            inode,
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
            crate::lock(&self.failures).push(failure);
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
        crate::lock(&self.sent).clone()
    }

    /// How many answers are still unclaimed.
    #[must_use]
    pub fn remaining(&self) -> usize {
        crate::lock(&self.replies).len()
    }

    /// Faults actually reached by sending or reading, in observation order.
    #[must_use]
    pub fn served_failures(&self) -> Vec<ScriptedFailure> {
        crate::lock(&self.failures).clone()
    }

    /// Fails a test when an expected request never claimed its response.
    pub fn assert_consumed(&self) {
        assert_eq!(self.remaining(), 0, "unclaimed scripted transport replies");
    }

    fn push(&self, reply: Result<ScriptedReply, HttpError>) {
        crate::lock(&self.replies).push_back(reply);
    }
}

#[async_trait]
impl HttpTransport for ScriptedTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        crate::lock(&self.sent).push(request);
        let next = crate::lock(&self.replies).pop_front();
        let reply = next.ok_or_else(|| HttpError::Transport {
            message: "the script has no answer for this request".to_owned(),
            possibly_delivered: false,
        })?;
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                crate::lock(&self.failures).push(ScriptedFailure::Request(error.clone()));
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
        crate::lock(&runner.script).push_back(events.into_iter().map(Ok).collect());
        runner
    }

    /// The same script, with its last run ending in a failure.
    ///
    /// # Panics
    ///
    /// When no run was scripted before it.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "a failure with no run to end is the caller's own mistake"
    )]
    pub fn then_failing(self, error: ProcessError) -> Self {
        crate::lock(&self.script)
            .back_mut()
            .expect("a failure belongs to a run that was scripted first")
            .push_back(Err(error));
        self
    }

    /// The same script, with another run after the ones already scripted.
    #[must_use]
    pub fn then_answering(self, events: Vec<PipelineEvent>) -> Self {
        crate::lock(&self.script).push_back(events.into_iter().map(Ok).collect());
        self
    }

    /// The stages of every pipeline that has been started, in order.
    #[must_use]
    pub fn started(&self) -> Vec<Vec<Command>> {
        crate::lock(&self.started).clone()
    }

    /// What every pipeline that has been started was fed, in order.
    #[must_use]
    pub fn fed(&self) -> Vec<Option<Vec<u8>>> {
        crate::lock(&self.fed).clone()
    }
}

#[async_trait]
impl PipelineSpawn for ScriptedPipeline {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        crate::lock(&self.started).push(pipeline.stages);
        crate::lock(&self.fed).push(pipeline.input);
        let script = crate::lock(&self.script).pop_front().unwrap_or_default();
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
        crate::lock(&self.asked).clone()
    }
}

#[async_trait]
impl UrlOpener for RecordingUrlOpener {
    async fn launch(&self, target: &str) -> LaunchOutcome {
        crate::lock(&self.asked).push(target.to_owned());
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
        crate::lock(&self.entries).get(key).cloned()
    }

    fn put(&self, key: &str, value: &str) {
        crate::lock(&self.entries).insert(key.to_owned(), value.to_owned());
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
        crate::lock(&self.entries).remove(key);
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
    memory_host_on(Arc::new(FixedClock::new()), files)
}

/// The same host, reading the time from a clock the test keeps.
#[must_use]
pub fn memory_host_on(clock: Arc<dyn Clock>, files: MemoryFileSystem) -> HostBuilder {
    let files = Arc::new(files);
    Host::builder(
        Capabilities::SANDBOXED,
        clock,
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
        crate::lock(&self.state.opened).clone()
    }

    fn push(&self, target: Result<String, LoopbackError>) {
        crate::lock(&self.state.targets).push_back(target);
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
        crate::lock(&self.state.opened).push(Opening {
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
        crate::lock(&self.state.targets)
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
        crate::lock(&self.script).push_back(chunk.into());
        self
    }

    /// The same child, failing every write to its standard input.
    #[must_use]
    pub fn refusing_writes(self) -> Self {
        crate::lock(&self.record).refuse_writes = true;
        self
    }

    /// Everything written to the child's standard input, in order.
    #[must_use]
    pub fn written(&self) -> Vec<Vec<u8>> {
        crate::lock(&self.record).written.clone()
    }

    /// Whether the child's standard input was closed.
    #[must_use]
    pub fn input_closed(&self) -> bool {
        crate::lock(&self.record).input_closed
    }

    /// Whether the child was told to end.
    #[must_use]
    pub fn terminated(&self) -> bool {
        crate::lock(&self.record).terminated
    }

    /// Whether the child was waited for.
    #[must_use]
    pub fn reaped(&self) -> bool {
        crate::lock(&self.record).reaped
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
        let mut record = crate::lock(&self.record);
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
        crate::lock(&self.record).input_closed = true;
    }

    async fn terminate(&mut self) {
        crate::lock(&self.record).terminated = true;
    }

    async fn reap(&mut self) -> Option<ExitStatus> {
        crate::lock(&self.record).reaped = true;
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
        let next = crate::lock(&self.script).pop_front();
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
        crate::lock(&self.script).push_back(Ok(event));
        self
    }

    /// The same handle, ending its events in a failure rather than running
    /// out.
    #[must_use]
    pub fn then_failing(self, error: TerminalSessionError) -> Self {
        crate::lock(&self.script).push_back(Err(error));
        self
    }

    /// The same handle, refusing every write, resize, and signal from here
    /// on, as [`TerminalHandle::write`] and its siblings do once a session
    /// has ended.
    #[must_use]
    pub fn ended(self) -> Self {
        crate::lock(&self.record).ended = true;
        self
    }

    /// Everything written to the session's standard input, in order.
    #[must_use]
    pub fn written(&self) -> Vec<Vec<u8>> {
        crate::lock(&self.record).written.clone()
    }

    /// Whether terminal end-of-input was delivered.
    #[must_use]
    pub fn input_closed(&self) -> bool {
        crate::lock(&self.record).input_closed
    }

    /// Every size the session was resized to, in order.
    #[must_use]
    pub fn resized(&self) -> Vec<TerminalSize> {
        crate::lock(&self.record).resized.clone()
    }

    /// Every signal the session was sent, in order.
    #[must_use]
    pub fn signalled(&self) -> Vec<TerminalSignal> {
        crate::lock(&self.record).signalled.clone()
    }

    /// The grace period the session was closed with, if it was closed.
    #[must_use]
    pub fn closed(&self) -> Option<Duration> {
        crate::lock(&self.record).closed
    }
}

#[async_trait]
impl TerminalHandle for ScriptedTerminalHandle {
    fn events(&mut self) -> Option<TerminalEvents> {
        let mut record = crate::lock(&self.record);
        if record.events_taken {
            return None;
        }
        record.events_taken = true;
        Some(Box::pin(ScriptedTerminalEvents {
            script: Arc::clone(&self.script),
        }))
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), TerminalSessionError> {
        let mut record = crate::lock(&self.record);
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.written.push(bytes.to_vec());
        Ok(())
    }

    async fn close_input(&self) -> Result<(), TerminalSessionError> {
        let mut record = crate::lock(&self.record);
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.input_closed = true;
        Ok(())
    }

    async fn resize(&self, size: TerminalSize) -> Result<(), TerminalSessionError> {
        let mut record = crate::lock(&self.record);
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.resized.push(size);
        Ok(())
    }

    async fn signal(&self, signal: TerminalSignal) -> Result<(), TerminalSessionError> {
        let mut record = crate::lock(&self.record);
        if record.ended {
            return Err(TerminalSessionError::Ended);
        }
        record.signalled.push(signal);
        Ok(())
    }

    async fn close(&self, grace: Duration) {
        let mut record = crate::lock(&self.record);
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
        Poll::Ready(crate::lock(&self.script).pop_front())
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
        crate::lock(&self.script).push_back(Ok(handle));
        self
    }

    /// The same seam, refusing the next call to [`TerminalSessions::open`]
    /// with `error`.
    #[must_use]
    pub fn then_refusing(self, error: TerminalSessionError) -> Self {
        crate::lock(&self.script).push_back(Err(error));
        self
    }

    /// Every launch this seam was asked to open, in order.
    #[must_use]
    pub fn opened(&self) -> Vec<TerminalLaunch> {
        crate::lock(&self.opened).clone()
    }
}

#[async_trait]
impl TerminalSessions for ScriptedTerminalSessions {
    async fn open(&self, launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError> {
        crate::lock(&self.opened).push(launch);
        match crate::lock(&self.script).pop_front() {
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
mod tests;
