use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use futures_executor::block_on;
use std::os::unix::fs::DirBuilderExt;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::{JournalId, JournalLoad, LoadBounds};
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, PrivateFileLock, PrivateStore, Stat,
};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_types::{ContentHash, UnixMillis};

const WAIT: Duration = Duration::from_secs(5);

pub(super) struct TestClock {
    millis: AtomicU64,
    started: Instant,
}
impl TestClock {
    pub(super) fn set(&self, millis: u64) {
        self.millis.store(millis, Ordering::SeqCst);
    }
    pub(super) fn millis(&self) -> u64 {
        self.millis.load(Ordering::SeqCst)
    }
}
impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.millis.load(Ordering::SeqCst))
    }
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

pub(super) struct Fixture {
    path: PathBuf,
    pub(super) clock: Arc<TestClock>,
    pub(super) cancel: CancelToken,
}
impl Fixture {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let path = base.join(format!(
                "trogonai-async-claim-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        clock: Arc::new(TestClock {
                            millis: AtomicU64::new(1_000),
                            started: Instant::now(),
                        }),
                        cancel: CancelToken::new(),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("real native private fixture: {error}"),
            }
        }
    }
    pub(super) fn request(
        &self,
        id: &JournalId,
        worker: &str,
        predecessor: Option<trogonai_harness_host::journal::JournalEpoch>,
    ) -> ClaimRequest {
        ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::new(30_000),
            recovery_limit: RecoveryLimit::new(1).unwrap(),
        }
    }
    pub(super) fn store(&self) -> Arc<DurableJournalStore> {
        self.with_root(open_private_dir(&self.path).unwrap())
    }
    fn with_root(&self, root: Arc<dyn PrivateDirHandle>) -> Arc<DurableJournalStore> {
        self.with_timer(root, Arc::new(BlockingTimer))
    }
    fn with_timer(&self, root: Arc<dyn PrivateDirHandle>, timer: Arc<dyn Timer>) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(root),
                self.clock.clone(),
                timer,
                self.cancel.clone(),
                DurableJournalLimits::new(32 * 1024 * 1024, Duration::from_secs(2)).unwrap(),
            )
            .unwrap(),
        )
    }
    pub(super) fn faulty(&self, faults: Arc<SyncFaults>) -> Arc<DurableJournalStore> {
        self.with_root(Arc::new(FaultyDirectory {
            inner: open_private_dir(&self.path).unwrap(),
            faults,
            gate: None,
        }))
    }
    pub(super) fn hold(&self, id: &JournalId) -> PrivateFileLock {
        let root = PrivateStore::new(open_private_dir(&self.path).unwrap());
        let leaf = LeafName::new(format!("journal-{}.lock", ContentHash::of(id.as_str().as_bytes()))).unwrap();
        block_on(root.lock(&leaf, Duration::ZERO, self.clock.as_ref(), &BlockingTimer, &self.cancel))
            .expect("actual independent native journal lock")
    }
    pub(super) fn waiter(&self, claim: WorkerClaim, operation: Operation) -> Waiter {
        let (events_tx, events) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let gate = Arc::new(Gate {
            events: events_tx.clone(),
            proceed: Mutex::new(proceed),
            native_contention: AtomicBool::new(false),
            observed: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
        });
        let store = self.with_timer(
            Arc::new(FaultyDirectory {
                inner: open_private_dir(&self.path).unwrap(),
                faults: Arc::new(SyncFaults::default()),
                gate: Some(gate.clone()),
            }),
            Arc::new(ContendedTimer { gate: gate.clone() }),
        );
        let thread = std::thread::spawn(move || {
            let result = block_on(async {
                match operation {
                    Operation::Confirm(access) => store.confirm_claim(&claim, access).await.map(|()| Reply::Confirmed),
                    Operation::Load(access, bounds) => {
                        store.load_claimed(&claim, access, bounds).await.map(Reply::Loaded)
                    }
                }
            });
            let _ = events_tx.send(Progress::Finished(result));
        });
        Waiter {
            events,
            release: Some(release),
            thread: Some(thread),
            gate,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            assert!(std::thread::panicking(), "native fixture cleanup: {error}");
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Confirm(ClaimAccess),
    Load(ClaimAccess, LoadBounds),
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Confirmed,
    Loaded(JournalLoad),
}
enum Progress {
    Contended,
    Finished(Result<Reply, HandoffError>),
}
struct Gate {
    events: mpsc::Sender<Progress>,
    proceed: Mutex<mpsc::Receiver<()>>,
    native_contention: AtomicBool,
    observed: AtomicBool,
    timed_out: AtomicBool,
}
impl Gate {
    fn contended(&self) {
        if !self.observed.swap(true, Ordering::SeqCst) {
            let _ = self.events.send(Progress::Contended);
            if self.proceed.lock().unwrap().recv_timeout(WAIT).is_err() {
                self.timed_out.store(true, Ordering::SeqCst);
            }
        }
    }
}
struct ContendedTimer {
    gate: Arc<Gate>,
}
#[async_trait::async_trait]
impl Timer for ContendedTimer {
    async fn sleep(&self, duration: Duration) {
        // Deliver the failed native attempt before delaying its retry so fixture
        // coordination cannot turn that obsolete result into a lock timeout.
        if self.gate.native_contention.load(Ordering::SeqCst) {
            self.gate.contended();
        }
        BlockingTimer.sleep(duration).await;
    }
}
pub(super) struct Waiter {
    events: mpsc::Receiver<Progress>,
    release: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    gate: Arc<Gate>,
}
impl Waiter {
    pub(super) fn require_real_contention(&self) {
        match self
            .events
            .recv_timeout(WAIT)
            .expect("bounded actual lock attempt or capability result")
        {
            Progress::Contended => {}
            Progress::Finished(result) => {
                panic!("async claim capability returned before the held native lock was observed: {result:?}")
            }
        }
        assert!(
            matches!(self.events.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "no authority/prefix is acknowledged while actual native lock is held"
        );
    }
    pub(super) fn finish(mut self) -> Result<Reply, HandoffError> {
        let _ = self.release.take().unwrap().send(());
        let result = match self.events.recv_timeout(WAIT).expect("bounded capability completion") {
            Progress::Finished(result) => result,
            Progress::Contended => panic!("one real contention observation per waiter"),
        };
        self.thread
            .take()
            .unwrap()
            .join()
            .expect("owned capability waiter exited");
        assert!(
            !self.gate.timed_out.load(Ordering::SeqCst),
            "finite gate fallback cannot establish a semantic receipt"
        );
        result
    }
}
impl Drop for Waiter {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(super) struct SyncFaults {
    pub(super) failures: AtomicUsize,
    pub(super) syncs: AtomicUsize,
    pub(super) renames: AtomicUsize,
}
struct FaultyDirectory {
    inner: Arc<dyn PrivateDirHandle>,
    faults: Arc<SyncFaults>,
    gate: Option<Arc<Gate>>,
}
#[async_trait::async_trait]
impl PrivateDirHandle for FaultyDirectory {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }

    async fn stat_child(&self, name: &LeafName) -> Result<Option<Stat>, HostFailureError> {
        self.inner.stat_child(name).await
    }

    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }

    async fn sync(&self) -> Result<(), HostFailureError> {
        self.faults.syncs.fetch_add(1, Ordering::SeqCst);
        let mut remaining = self.faults.failures.load(Ordering::SeqCst);
        while remaining != 0 {
            match self.faults.failures.compare_exchange_weak(
                remaining,
                remaining - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => {
                    return Err(HostFailureError::Other("injected directory sync failure".to_owned()));
                }
                Err(current) => remaining = current,
            }
        }
        self.inner.sync().await
    }

    async fn open_or_create_child_dir(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_or_create_child_dir(name, mode).await
    }

    async fn open_or_create_child_file(
        &self,
        name: &LeafName,
        mode: Mode,
    ) -> Result<Opened<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner
            .open_or_create_child_file(name, mode)
            .await
            .map(|opened| match opened {
                Opened::Existing(inner) => Opened::Existing(Box::new(ObservedFile {
                    inner,
                    gate: self.gate.clone(),
                }) as Box<dyn PrivateFileHandle>),
                Opened::Created(inner) => Opened::Created(Box::new(ObservedFile {
                    inner,
                    gate: self.gate.clone(),
                }) as Box<dyn PrivateFileHandle>),
            })
    }

    async fn children(&self) -> Result<Vec<LeafName>, HostFailureError> {
        self.inner.children().await
    }

    async fn open_child_dir(&self, name: &LeafName) -> Result<Option<Arc<dyn PrivateDirHandle>>, HostFailureError> {
        self.inner.open_child_dir(name).await
    }

    async fn open_child_file(&self, name: &LeafName) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_child_file(name).await
    }

    async fn open_existing_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_child_file(name).await
    }

    async fn open_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_linked_child_file(name).await
    }

    async fn open_existing_linked_child_file(
        &self,
        name: &LeafName,
    ) -> Result<Option<Box<dyn PrivateFileHandle>>, HostFailureError> {
        self.inner.open_existing_linked_child_file(name).await
    }

    async fn create_temp_child(
        &self,
        base: &LeafName,
        mode: Mode,
    ) -> Result<(LeafName, Box<dyn PrivateFileHandle>), HostFailureError> {
        self.inner.create_temp_child(base, mode).await
    }

    async fn rename_child(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child(from, to).await?;
        self.faults.renames.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn rename_child_exclusive(&self, from: &LeafName, to: &LeafName) -> Result<(), HostFailureError> {
        self.inner.rename_child_exclusive(from, to).await
    }

    async fn rename_child_into(
        &self,
        from: &LeafName,
        into: &dyn PrivateDirHandle,
        to: &LeafName,
    ) -> Result<(), HostFailureError> {
        self.inner.rename_child_into(from, into, to).await
    }

    async fn remove_child(&self, name: &LeafName) -> Result<(), HostFailureError> {
        self.inner.remove_child(name).await
    }
}

struct ObservedFile {
    inner: Box<dyn PrivateFileHandle>,
    gate: Option<Arc<Gate>>,
}
#[async_trait::async_trait]
impl PrivateFileHandle for ObservedFile {
    async fn stat(&self) -> Result<Stat, HostFailureError> {
        self.inner.stat().await
    }
    async fn set_permissions(&self, mode: Mode) -> Result<(), HostFailureError> {
        self.inner.set_permissions(mode).await
    }
    async fn read_all(&self, limit: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_all(limit).await
    }
    async fn read_range(&self, offset: u64, len: usize) -> Result<Vec<u8>, HostFailureError> {
        self.inner.read_range(offset, len).await
    }
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_all(bytes).await
    }
    async fn write_at(&mut self, offset: u64, bytes: &[u8]) -> Result<(), HostFailureError> {
        self.inner.write_at(offset, bytes).await
    }
    async fn set_length(&mut self, length: u64) -> Result<(), HostFailureError> {
        self.inner.set_length(length).await
    }
    async fn sync(&self) -> Result<(), HostFailureError> {
        self.inner.sync().await
    }
    async fn try_lock(&self) -> Result<bool, HostFailureError> {
        let result = self.inner.try_lock().await;
        if matches!(result, Ok(false))
            && let Some(gate) = &self.gate
        {
            gate.native_contention.store(true, Ordering::SeqCst);
        }
        result
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}
