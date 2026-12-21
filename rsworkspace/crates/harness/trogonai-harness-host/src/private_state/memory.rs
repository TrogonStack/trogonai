//! A private-state directory that lives in memory.
//!
//! The rules in [`super`] are worth having only if they hold when the
//! filesystem misbehaves, and a real filesystem will not misbehave on request.
//! This one will: it can refuse to sync, refuse to set permissions, claim not to
//! know what a lock is, and hold a symlink or a second hard link where a file
//! was expected.

use core::sync::atomic::{AtomicU64, Ordering};
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

use async_trait::async_trait;

use crate::lock;

use super::{FileKind, HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, Stat};

/// The failures this host can be asked to produce.
///
/// Here they belong to the host, so the code under test has no parameter that only tests pass.
#[derive(Debug, Clone, Default)]
pub struct Faults {
    state: Arc<Mutex<FaultState>>,
}

#[derive(Debug, Default)]
struct FaultState {
    file_sync_gate: Option<FileSyncGate>,
    file_sync: bool,
    file_sync_calls: u32,
    file_sync_fails_at: Option<u32>,
    dir_sync: bool,
    dir_sync_calls: u32,
    dir_sync_fails_at: Option<u32>,
    dir_sync_held_at: Option<(u32, FileSyncGate)>,
    rename: bool,
    permissions: bool,
    locks: bool,
    reads: bool,
    write_pattern: Option<Vec<u8>>,
    write_failure_latched: bool,
    refused_writes: u32,
}

/// A deterministic pause at a file or directory sync, without holding host or file locks.
#[derive(Debug, Clone, Default)]
pub struct FileSyncGate {
    state: Arc<Mutex<FileSyncGateState>>,
}

#[derive(Debug, Default)]
struct FileSyncGateState {
    entered: bool,
    released: bool,
    waiters: Vec<Waker>,
}

impl FileSyncGate {
    /// Whether a sync has reached the pause.
    #[must_use]
    pub fn entered(&self) -> bool {
        lock(&self.state).entered
    }

    /// Releases current and future syncs held by this gate.
    pub fn release(&self) {
        let waiters = {
            let mut state = lock(&self.state);
            state.released = true;
            std::mem::take(&mut state.waiters)
        };
        for waiter in waiters {
            waiter.wake();
        }
    }

    async fn wait(&self) {
        std::future::poll_fn(|cx| {
            let mut state = lock(&self.state);
            if state.released {
                return Poll::Ready(());
            }
            state.entered = true;
            if !state.waiters.iter().any(|waker| waker.will_wake(cx.waker())) {
                state.waiters.push(cx.waker().clone());
            }
            Poll::Pending
        })
        .await;
    }
}

impl Faults {
    /// Holds file syncs until the returned gate is released or faults heal.
    /// Replacing an earlier gate releases its waiters first.
    #[must_use]
    pub fn hold_file_sync(&self) -> FileSyncGate {
        let gate = FileSyncGate::default();
        let previous = self.edit(|state| state.file_sync_gate.replace(gate.clone()));
        if let Some(previous) = previous {
            previous.release();
        }
        gate
    }
    /// Flushing a file's contents fails from now on.
    pub fn fail_file_sync(&self) {
        self.edit(|state| state.file_sync = true);
    }

    /// Only the `call`th file sync from now on fails, counting from one.
    ///
    /// A sticky fault cannot say that, and one failed file sync is the case where bytes reached
    /// the file but may not have reached storage, which the caller has to carry on from.
    pub fn fail_file_sync_at(&self, call: u32) {
        self.edit(|state| {
            state.file_sync_calls = 0;
            state.file_sync_fails_at = Some(call);
        });
    }

    /// Flushing a directory's names fails from now on.
    ///
    /// In `trogonai-harness-session`, a directory sync only happens on a namespace rebind
    /// (`confirm_namespace_if_required`), a compaction or migration publish
    /// (the log-generation replace and its rollback, and legacy cleanup), a
    /// native session's staging directory being created and then published,
    /// or an archive rewrite, never on a plain, same-workspace,
    /// same-language turn commit. `ConversationWriter::write_prepared` syncs the events
    /// file it just wrote to (a file sync), not the directory that holds it.
    /// A test that wants to fail an ordinary turn's persistence needs
    /// `fail_file_sync`; `fail_dir_sync` will arm a fault that write never
    /// reaches, and the test will pass or fail for an unrelated reason.
    pub fn fail_dir_sync(&self) {
        self.edit(|state| state.dir_sync = true);
    }

    /// Only the `call`th directory sync from now on fails, counting from one.
    ///
    /// A sticky fault cannot say that, and one failed sync is the case where a name reached the
    /// directory but may not have reached storage, which the caller has to carry on from.
    pub fn fail_dir_sync_at(&self, call: u32) {
        self.edit(|state| {
            state.dir_sync_calls = 0;
            state.dir_sync_fails_at = Some(call);
        });
    }

    /// Holds only the `call`th directory sync from now on, counting from one, until the returned
    /// gate is released or faults heal. Replacing an earlier gate releases its waiters first.
    #[must_use]
    pub fn hold_dir_sync_at(&self, call: u32) -> FileSyncGate {
        let gate = FileSyncGate::default();
        let previous = self.edit(|state| {
            state.dir_sync_calls = 0;
            state.dir_sync_held_at.replace((call, gate.clone()))
        });
        if let Some((_, previous)) = previous {
            previous.release();
        }
        gate
    }

    /// How many directory syncs this host has been asked for since arming.
    pub fn dir_syncs(&self) -> u32 {
        self.edit(|state| state.dir_sync_calls)
    }

    /// Renaming fails from now on.
    pub fn fail_rename(&self) {
        self.edit(|state| state.rename = true);
    }

    /// This host cannot set permissions at all.
    pub fn refuse_permissions(&self) {
        self.edit(|state| state.permissions = true);
    }

    /// This host has no advisory locks.
    pub fn refuse_locks(&self) {
        self.edit(|state| state.locks = true);
    }

    /// Reading a file's contents fails from now on.
    ///
    /// A file that is there and cannot be read is the case a reader of private
    /// state must not confuse with a file that is not there.
    pub fn fail_reads(&self) {
        self.edit(|state| state.reads = true);
    }

    /// Keeps storage unwritable after a targeted payload without counting metadata writes.
    ///
    /// # Panics
    /// Panics when the pattern is empty.
    pub fn fail_writes_on_payload(&self, pattern: &[u8]) {
        assert!(!pattern.is_empty(), "a write refusal needs a nonempty pattern");
        self.edit(|state| {
            state.write_pattern = Some(pattern.to_vec());
            state.write_failure_latched = false;
            state.refused_writes = 0;
        });
    }

    /// Proves that a targeted storage failure was reached.
    #[must_use]
    pub fn refused_writes(&self) -> u32 {
        self.edit(|state| state.refused_writes)
    }

    fn refuses_write(&self, bytes: &[u8]) -> bool {
        self.edit(|state| {
            let refused = state.write_failure_latched
                || state
                    .write_pattern
                    .as_ref()
                    .is_some_and(|pattern| bytes.windows(pattern.len()).any(|window| window == pattern));
            if refused {
                state.write_failure_latched = true;
                state.refused_writes = state.refused_writes.saturating_add(1);
            }
            refused
        })
    }

    /// Every fault is lifted, and this host works again.
    pub fn heal(&self) {
        let healed = self.edit(std::mem::take);
        let dir_sync_gate = healed.dir_sync_held_at.map(|(_, gate)| gate);
        for gate in healed.file_sync_gate.into_iter().chain(dir_sync_gate) {
            gate.release();
        }
    }

    fn edit<T>(&self, change: impl FnOnce(&mut FaultState) -> T) -> T {
        change(&mut lock(&self.state))
    }

    fn read(&self, question: impl FnOnce(&FaultState) -> bool) -> bool {
        question(&lock(&self.state))
    }
}

/// The numbers this host tells its entries apart by.
///
/// One counter is shared by a directory and everything under it, so an entry
/// made after another has a higher number than it, and a moment recorded after
/// another is later than it. That is the whole of what a caller comparing two
/// stats is entitled to rely on from a real host too.
#[derive(Debug)]
struct Identities {
    entries: AtomicU64,
    moments: AtomicU64,
    device: u64,
}

impl Default for Identities {
    fn default() -> Self {
        // One of these per tree, so two trees made separately are two stores.
        static STORES: AtomicU64 = AtomicU64::new(0);

        Self {
            entries: AtomicU64::new(0),
            moments: AtomicU64::new(0),
            device: STORES.fetch_add(1, Ordering::Relaxed) + 1,
        }
    }
}

impl Identities {
    /// A number no entry made before this one has.
    fn entry(&self) -> u64 {
        self.entries.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// A moment later than every moment handed out before it.
    ///
    /// Spaced a millisecond apart, so a host that reports whole milliseconds
    /// still tells two of them apart.
    fn moment(&self) -> i128 {
        i128::from(self.moments.fetch_add(1, Ordering::Relaxed) + 1) * 1_000_000
    }
}

#[derive(Debug)]
struct FileState {
    bytes: Vec<u8>,
    mode: Mode,
    links: u64,
    locked: bool,
    inode: u64,
    device: u64,
    modified_ns: i128,
    changed_ns: i128,
}

impl FileState {
    fn stat(&self) -> Stat {
        Stat {
            kind: FileKind::File,
            links: self.links,
            mode: self.mode,
            size: self.bytes.len() as u64,
            inode: self.inode,
            device: self.device,
            modified_ns: self.modified_ns,
            changed_ns: self.changed_ns,
            owner: None,
        }
    }
}

enum Entry {
    File(Arc<Mutex<FileState>>),
    Dir(Arc<MemoryPrivateDir>),
    Symlink {
        inode: u64,
        device: u64,
        at_ns: i128,
        /// What the link reaches, for a link that reaches anything.
        ///
        /// Held rather than named, because the file a link points at is
        /// somewhere this tree cannot otherwise reach -- that is the case a
        /// link is put here to stand for. `None` is a link to nothing.
        target: Option<Arc<Mutex<FileState>>>,
    },
    Socket {
        inode: u64,
        device: u64,
        at_ns: i128,
        mode: Mode,
    },
}

impl Entry {
    fn stat(&self) -> Stat {
        match self {
            Self::File(file) => lock(file).stat(),
            Self::Dir(dir) => dir.own_stat(),
            Self::Symlink {
                inode, device, at_ns, ..
            } => Stat {
                kind: FileKind::Other,
                links: 1,
                mode: Mode::new(0o777),
                size: 0,
                inode: *inode,
                device: *device,
                modified_ns: *at_ns,
                changed_ns: *at_ns,
                owner: None,
            },
            Self::Socket {
                inode,
                device,
                at_ns,
                mode,
            } => Stat {
                kind: FileKind::Socket,
                links: 1,
                mode: *mode,
                size: 0,
                inode: *inode,
                device: *device,
                modified_ns: *at_ns,
                changed_ns: *at_ns,
                owner: None,
            },
        }
    }
}

#[derive(Default)]
struct DirState {
    entries: BTreeMap<String, Entry>,
    temp_names_minted: u64,
}

/// A directory of private state, held in memory.
pub struct MemoryPrivateDir {
    mode: Mutex<Mode>,
    state: Mutex<DirState>,
    faults: Faults,
    identities: Arc<Identities>,
    inode: u64,
    times: Mutex<(i128, i128)>,
}

impl std::fmt::Debug for MemoryPrivateDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryPrivateDir")
            .field("names", &self.names())
            .finish()
    }
}

impl MemoryPrivateDir {
    /// An empty private directory.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Self::with_faults(Mode::PRIVATE_DIR, Faults::default())
    }

    /// An empty directory with the permissions it was found with.
    #[must_use]
    pub fn with_mode(mode: Mode) -> Arc<Self> {
        Self::with_faults(mode, Faults::default())
    }

    fn with_faults(mode: Mode, faults: Faults) -> Arc<Self> {
        Self::under(mode, faults, Arc::new(Identities::default()))
    }

    fn under(mode: Mode, faults: Faults, identities: Arc<Identities>) -> Arc<Self> {
        let inode = identities.entry();
        let at = identities.moment();
        Arc::new(Self {
            mode: Mutex::new(mode),
            state: Mutex::new(DirState::default()),
            faults,
            identities,
            inode,
            times: Mutex::new((at, at)),
        })
    }

    /// A file as this host would have made it, freshly numbered and stamped.
    fn new_file(&self, bytes: Vec<u8>, mode: Mode, links: u64) -> Arc<Mutex<FileState>> {
        let at = self.identities.moment();
        Arc::new(Mutex::new(FileState {
            bytes,
            mode,
            links,
            locked: false,
            inode: self.identities.entry(),
            device: self.identities.device,
            modified_ns: at,
            changed_ns: at,
        }))
    }

    /// The failures this directory and everything under it will produce.
    #[must_use]
    pub fn faults(&self) -> &Faults {
        &self.faults
    }

    /// Puts a file there, as something other than the runtime would have left it.
    pub fn put_file(&self, name: &str, bytes: impl Into<Vec<u8>>, mode: Mode) {
        self.put_linked_file(name, bytes, mode, 1);
    }

    /// Puts a file there that something else also has a name for.
    pub fn put_linked_file(&self, name: &str, bytes: impl Into<Vec<u8>>, mode: Mode, links: u64) {
        self.insert_file(name, bytes.into(), mode, links);
    }

    /// Puts a file there and hands back the file just put.
    fn insert_file(&self, name: &str, bytes: Vec<u8>, mode: Mode, links: u64) -> Arc<Mutex<FileState>> {
        let file = self.new_file(bytes, mode, links);
        self.edit(|state| state.entries.insert(name.to_owned(), Entry::File(Arc::clone(&file))));
        self.touched();
        file
    }

    /// Puts a symlink there, pointing at nothing this host can reach.
    pub fn put_symlink(&self, name: &str) {
        self.put_link(name, None);
    }

    /// Puts a symlink there, pointing at a file outside this tree.
    ///
    /// The file is held by the link alone, so nothing in this directory names
    /// it: that is what a settings file kept in somebody's dotfiles and linked
    /// into their profile looks like from inside the profile.
    pub fn put_symlink_to(&self, name: &str, bytes: impl Into<Vec<u8>>, mode: Mode) {
        let target = self.new_file(bytes.into(), mode, 1);
        self.put_link(name, Some(target));
    }

    fn put_link(&self, name: &str, target: Option<Arc<Mutex<FileState>>>) {
        let entry = Entry::Symlink {
            inode: self.identities.entry(),
            device: self.identities.device,
            at_ns: self.identities.moment(),
            target,
        };
        self.edit(|state| state.entries.insert(name.to_owned(), entry));
        self.touched();
    }

    /// What the link of this name reaches, for a test that has to read it.
    #[must_use]
    pub fn read_through_link(&self, name: &str) -> Option<Vec<u8>> {
        self.edit(|state| match state.entries.get(name) {
            Some(Entry::Symlink { target: Some(file), .. }) => Some(lock(file).bytes.clone()),
            _ => None,
        })
    }

    /// Puts a socket-shaped entry there, as a bound endpoint would leave one.
    pub fn put_socket(&self, name: &str, mode: Mode) {
        let entry = Entry::Socket {
            inode: self.identities.entry(),
            device: self.identities.device,
            at_ns: self.identities.moment(),
            mode,
        };
        self.edit(|state| state.entries.insert(name.to_owned(), entry));
        self.touched();
    }

    /// Puts a subdirectory there, with the permissions it was found with.
    pub fn put_dir(&self, name: &str, mode: Mode) -> Arc<Self> {
        let dir = Self::under(mode, self.faults.clone(), Arc::clone(&self.identities));
        self.edit(|state| state.entries.insert(name.to_owned(), Entry::Dir(Arc::clone(&dir))));
        self.touched();
        dir
    }

    /// Puts a subdirectory there that fails on its own terms.
    ///
    /// A directory under a failing one fails with it, which is what a disk going bad looks
    /// like.
    pub fn put_isolated_dir(&self, name: &str, mode: Mode) -> Arc<Self> {
        let dir = Self::under(mode, Faults::default(), Arc::clone(&self.identities));
        self.edit(|state| state.entries.insert(name.to_owned(), Entry::Dir(Arc::clone(&dir))));
        self.touched();
        dir
    }

    /// Takes a file's lock, as another process would hold it.
    ///
    /// # Panics
    ///
    /// When no file has that name: the test asked for a lock on nothing.
    #[expect(
        clippy::expect_used,
        reason = "naming a file that is not there is the test's own mistake"
    )]
    pub fn hold_lock(&self, name: &str) {
        let file = self.file(name).expect("a file to lock");
        lock(&file).locked = true;
    }

    /// Releases a file's lock, as the process holding it would let go.
    ///
    /// The counterpart to [`Self::hold_lock`], for a test that has to outlive
    /// the hold. Releasing through a handle instead would be a call that
    /// succeeds while meaning nothing: [`PrivateFileHandle::unlock`] releases
    /// the lock its own handle holds, and a test that never took one holds
    /// none.
    ///
    /// # Panics
    ///
    /// When no file has that name: the test asked for a lock on nothing.
    #[expect(
        clippy::expect_used,
        reason = "naming a file that is not there is the test's own mistake"
    )]
    pub fn release_lock(&self, name: &str) {
        let file = self.file(name).expect("a file to unlock");
        lock(&file).locked = false;
    }

    /// What a file there contains, if a file is there.
    #[must_use]
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        let file = self.file(name)?;
        let bytes = lock(&file).bytes.clone();
        Some(bytes)
    }

    /// What a file there is permitted, if a file is there.
    #[must_use]
    pub fn mode_of(&self, name: &str) -> Option<Mode> {
        let file = self.file(name)?;
        let mode = lock(&file).mode;
        Some(mode)
    }

    /// What a directory there is, if a directory is there.
    ///
    /// The counterpart to [`Self::read`] for the entries that hold entries.
    /// A test that wants to act on a directory the code under test made, rather
    /// than on one it put there itself, has no other way in: the code holds it
    /// as a [`PrivateDirHandle`], and none of what this type offers a test is on
    /// that trait. Reaching for [`Self::put_dir`] instead would replace the
    /// directory being reached for.
    #[must_use]
    pub fn dir(&self, name: &str) -> Option<Arc<Self>> {
        let state = lock(&self.state);
        match state.entries.get(name) {
            Some(Entry::Dir(dir)) => Some(Arc::clone(dir)),
            _ => None,
        }
    }

    /// Every name in the directory, in order.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        lock(&self.state).entries.keys().cloned().collect()
    }

    fn own_stat(&self) -> Stat {
        let (modified_ns, changed_ns) = *lock(&self.times);
        Stat {
            kind: FileKind::Directory,
            links: 1,
            mode: *lock(&self.mode),
            size: 0,
            inode: self.inode,
            device: self.identities.device,
            modified_ns,
            changed_ns,
            owner: None,
        }
    }

    /// Records that the directory's own contents just changed.
    fn touched(&self) {
        let at = self.identities.moment();
        let mut times = lock(&self.times);
        *times = (at, at);
    }

    fn file(&self, name: &str) -> Option<Arc<Mutex<FileState>>> {
        let state = lock(&self.state);
        match state.entries.get(name) {
            Some(Entry::File(file)) => Some(Arc::clone(file)),
            _ => None,
        }
    }

    fn edit<T>(&self, change: impl FnOnce(&mut DirState) -> T) -> T {
        change(&mut lock(&self.state))
    }
}

#[async_trait]
impl PrivateDirHandle for MemoryPrivateDir {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        Ok(self.own_stat())
    }

    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        Ok(self.edit(|state| state.entries.get(name.as_str()).map(Entry::stat)))
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        if self.faults.read(|state| state.permissions) {
            return Err(HostFailureError::PermissionsUnsupported);
        }
        *lock(&self.mode) = mode;
        Ok(())
    }

    async fn sync(&self) -> Result<(), HostFailureError> {
        let (refused, gate) = self.faults.edit(|state| {
            if state.dir_sync {
                return (true, None);
            }
            state.dir_sync_calls += 1;
            let call = state.dir_sync_calls;
            let gate = state.dir_sync_held_at.as_ref().filter(|(held, _)| *held == call);
            (
                state.dir_sync_fails_at == Some(call),
                gate.map(|(_, gate)| gate.clone()),
            )
        });
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if refused {
            return Err(HostFailureError::Other("directory sync refused".to_owned()));
        }
        Ok(())
    }

    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        Ok(self.edit(|state| {
            state
                .entries
                .keys()
                .filter_map(|name| LeafName::new(name.clone()).ok())
                .collect()
        }))
    }

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        let existing = self.edit(|state| match state.entries.get(name.as_str()) {
            Some(Entry::Dir(dir)) => Ok(Some(Arc::clone(dir))),
            Some(Entry::File(_)) => Err(HostFailureError::WrongKind),
            Some(Entry::Symlink { .. }) => Err(HostFailureError::Symlink),
            Some(Entry::Socket { .. }) => Err(HostFailureError::WrongKind),
            None => Ok(None),
        })?;
        if let Some(dir) = existing {
            return Ok(Opened::Existing(dir as Arc<dyn PrivateDirHandle>));
        }
        let made = self.put_dir(name.as_str(), mode);
        Ok(Opened::Created(made as Arc<dyn PrivateDirHandle>))
    }

    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let existing = self.edit(|state| match state.entries.get(name.as_str()) {
            Some(Entry::File(file)) => Ok(Some(Arc::clone(file))),
            Some(Entry::Dir(_)) => Err(HostFailureError::WrongKind),
            Some(Entry::Symlink { .. }) => Err(HostFailureError::Symlink),
            Some(Entry::Socket { .. }) => Err(HostFailureError::WrongKind),
            None => Ok(None),
        })?;
        if let Some(file) = existing {
            return Ok(Opened::Existing(self.handle(file)));
        }
        let file = self.insert_file(name.as_str(), Vec::new(), mode, 1);
        Ok(Opened::Created(self.handle(file)))
    }

    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.edit(|state| match state.entries.get(name.as_str()) {
            Some(Entry::Dir(dir)) => Ok(Some(Arc::clone(dir) as Arc<dyn PrivateDirHandle>)),
            Some(Entry::File(_)) => Err(HostFailureError::WrongKind),
            Some(Entry::Symlink { .. }) => Err(HostFailureError::Symlink),
            Some(Entry::Socket { .. }) => Err(HostFailureError::WrongKind),
            None => Ok(None),
        })
    }

    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let existing = self.edit(|state| match state.entries.get(name.as_str()) {
            Some(Entry::File(file)) => Ok(Some(Arc::clone(file))),
            Some(Entry::Dir(_)) => Err(HostFailureError::WrongKind),
            Some(Entry::Symlink { .. }) => Err(HostFailureError::Symlink),
            Some(Entry::Socket { .. }) => Err(HostFailureError::WrongKind),
            None => Ok(None),
        })?;
        Ok(existing.map(|file| self.handle(file)))
    }

    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.open_child_file(name).await
    }

    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        let existing = self.edit(|state| match state.entries.get(name.as_str()) {
            Some(Entry::File(file)) => Ok(Some(Arc::clone(file))),
            Some(Entry::Symlink { target, .. }) => Ok(target.as_ref().map(Arc::clone)),
            Some(Entry::Dir(_) | Entry::Socket { .. }) => Err(HostFailureError::WrongKind),
            None => Ok(None),
        })?;
        Ok(existing.map(|file| self.handle(file)))
    }

    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.open_linked_child_file(name).await
    }

    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        let minted = self.edit(|state| {
            state.temp_names_minted += 1;
            state.temp_names_minted
        });
        #[expect(
            clippy::expect_used,
            reason = "a leaf name with a dot prefix and a hex suffix is still a leaf name"
        )]
        let name = LeafName::new(format!(".{base}.tmp.{minted:016x}")).expect("a temp name is a leaf name");
        if self.edit(|state| state.entries.contains_key(name.as_str())) {
            return Err(HostFailureError::AlreadyExists);
        }
        let file = self.insert_file(name.as_str(), Vec::new(), mode, 1);
        Ok((name, self.handle(file)))
    }

    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        if self.faults.read(|state| state.rename) {
            return Err(HostFailureError::Other("rename refused".to_owned()));
        }
        self.edit(|state| {
            let moved = state.entries.remove(from.as_str()).ok_or(HostFailureError::NotFound)?;
            state.entries.insert(to.as_str().to_owned(), moved);
            Ok(())
        })?;
        self.touched();
        Ok(())
    }

    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        if self.faults.read(|state| state.rename) {
            return Err(HostFailureError::Other("rename refused".to_owned()));
        }
        self.edit(|state| {
            if state.entries.contains_key(to.as_str()) {
                return Err(HostFailureError::AlreadyExists);
            }
            let moved = state.entries.remove(from.as_str()).ok_or(HostFailureError::NotFound)?;
            state.entries.insert(to.as_str().to_owned(), moved);
            Ok(())
        })?;
        self.touched();
        Ok(())
    }

    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        if self.faults.read(|state| state.rename) {
            return Err(HostFailureError::Other("rename refused".to_owned()));
        }
        let Some(target) = (into.host_dir() as &dyn Any).downcast_ref::<Self>() else {
            return Err(HostFailureError::Other(
                "the directory moved into is not this host's".to_owned(),
            ));
        };
        let moved = self.edit(|state| state.entries.remove(from.as_str()).ok_or(HostFailureError::NotFound))?;
        target.edit(|state| state.entries.insert(to.as_str().to_owned(), moved));
        self.touched();
        target.touched();
        Ok(())
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.edit(|state| {
            let entry = state.entries.get(name.as_str()).ok_or(HostFailureError::NotFound)?;
            if let Entry::Dir(dir) = entry
                && !dir.edit(|held| held.entries.is_empty())
            {
                return Err(HostFailureError::NotEmpty);
            }
            state.entries.remove(name.as_str());
            Ok(())
        })?;
        self.touched();
        Ok(())
    }
}

impl MemoryPrivateDir {
    fn handle(&self, file: Arc<Mutex<FileState>>) -> Box<dyn PrivateFileHandle> {
        Box::new(MemoryPrivateFile {
            file,
            faults: self.faults.clone(),
            identities: Arc::clone(&self.identities),
        })
    }
}

/// An open file in a [`MemoryPrivateDir`].
struct MemoryPrivateFile {
    file: Arc<Mutex<FileState>>,
    faults: Faults,
    identities: Arc<Identities>,
}

impl MemoryPrivateFile {
    fn edit<T>(&self, change: impl FnOnce(&mut FileState) -> T) -> T {
        change(&mut lock(&self.file))
    }
}

#[async_trait]
impl PrivateFileHandle for MemoryPrivateFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        Ok(self.edit(|file| file.stat()))
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        if self.faults.read(|state| state.permissions) {
            return Err(HostFailureError::PermissionsUnsupported);
        }
        let at = self.identities.moment();
        self.edit(|file| {
            file.mode = mode;
            file.changed_ns = at;
        });
        Ok(())
    }

    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        if self.faults.read(|state| state.reads) {
            return Err(HostFailureError::Other("read refused".to_owned()));
        }
        self.edit(|file| {
            if file.bytes.len() > limit {
                return Err(HostFailureError::TooLarge);
            }
            Ok(file.bytes.clone())
        })
    }

    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        if self.faults.read(|state| state.reads) {
            return Err(HostFailureError::Other("read refused".to_owned()));
        }
        Ok(self.edit(|file| {
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(file.bytes.len());
            let end = start.saturating_add(len).min(file.bytes.len());
            file.bytes[start..end].to_vec()
        }))
    }

    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        if self.faults.refuses_write(bytes) {
            return Err(HostFailureError::Other("write refused".to_owned()));
        }
        let at = self.identities.moment();
        self.edit(|file| {
            file.bytes = bytes.to_vec();
            file.modified_ns = at;
            file.changed_ns = at;
        });
        Ok(())
    }

    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        if self.faults.refuses_write(bytes) {
            return Err(HostFailureError::Other("write refused".to_owned()));
        }
        let at = self.identities.moment();
        let start = usize::try_from(offset).map_err(|_| HostFailureError::TooLarge)?;
        self.edit(|file| {
            let end = start.checked_add(bytes.len()).ok_or(HostFailureError::TooLarge)?;
            if file.bytes.len() < end {
                file.bytes.resize(end, 0);
            }
            file.bytes[start..end].copy_from_slice(bytes);
            file.modified_ns = at;
            file.changed_ns = at;
            Ok(())
        })
    }

    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        let at = self.identities.moment();
        let end = usize::try_from(length).map_err(|_| HostFailureError::TooLarge)?;
        self.edit(|file| {
            file.bytes.resize(end, 0);
            file.modified_ns = at;
            file.changed_ns = at;
            Ok(())
        })
    }

    async fn sync(&self) -> Result<(), HostFailureError> {
        let gate = self.faults.edit(|state| state.file_sync_gate.clone());
        if let Some(gate) = gate {
            gate.wait().await;
        }
        let refused = self.faults.edit(|state| {
            if state.file_sync {
                return true;
            }
            state.file_sync_calls += 1;
            state.file_sync_fails_at == Some(state.file_sync_calls)
        });
        if refused {
            return Err(HostFailureError::Other("file sync refused".to_owned()));
        }
        Ok(())
    }

    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        if self.faults.read(|state| state.locks) {
            return Err(HostFailureError::LocksUnsupported);
        }
        Ok(self.edit(|file| {
            if file.locked {
                false
            } else {
                file.locked = true;
                true
            }
        }))
    }

    fn unlock(&self) {
        self.edit(|file| file.locked = false);
    }
}
