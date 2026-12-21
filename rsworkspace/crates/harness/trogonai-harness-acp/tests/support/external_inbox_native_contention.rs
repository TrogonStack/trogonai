use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures_channel::mpsc as async_mpsc;
use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::ExternalWorkError;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalStore, LoadBounds};
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, PrivateStore, Stat,
};
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_types::{ContentHash, UnixMillis};

use super::{journal_id, operation, producer, progress};

const WAIT: Duration = Duration::from_secs(5);

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let path = base.join(format!(
                "trogonai-external-registration-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private native registration fixture: {error}"),
            }
        }
    }
    fn store(&self, root: Arc<dyn PrivateDirHandle>) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(root),
                Arc::new(SystemClock::new()),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::new(32 * 1024 * 1024, Duration::from_secs(2)).unwrap(),
            )
            .unwrap(),
        )
    }
    fn request(&self, worker: &str, predecessor: Option<trogonai_harness_host::journal::JournalEpoch>) -> ClaimRequest {
        let now = UnixMillis::from_system_time(SystemClock::new().now()).unwrap();
        ClaimRequest {
            journal_id: journal_id(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::new(now.as_millis() + 60_000),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        }
    }
    fn seeded(&self) -> (Arc<DurableJournalStore>, WorkerClaim) {
        let store = self.store(open_private_dir(&self.0).unwrap());
        let claim = block_on(async {
            let mut journal = Journal::open(store.clone(), journal_id()).await.unwrap();
            journal
                .append(JournalEvent::TurnProgress(Box::new(progress())))
                .await
                .unwrap();
            journal
                .append(JournalEvent::ToolIntent(vec![operation().call]))
                .await
                .unwrap();
            store.claim(self.request("registering-worker", None)).await.unwrap()
        });
        (store, claim)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            assert!(std::thread::panicking(), "native registration cleanup: {error}");
        }
    }
}

enum Event {
    Contended,
    OwnerTimedOut,
}
struct Observation {
    contended: AtomicBool,
    events: async_mpsc::UnboundedSender<Event>,
}
struct ObservedDirectory {
    inner: Arc<dyn PrivateDirHandle>,
    observation: Arc<Observation>,
}

#[test]
fn registration_waits_for_real_native_claim_contention_and_persists_exactly_once() {
    let directory = Directory::new();
    let (store, claim) = directory.seeded();
    let prefix = block_on(store.load(&journal_id(), LoadBounds::default())).unwrap();
    let (events_tx, mut events) = async_mpsc::unbounded();
    let observation = Arc::new(Observation {
        contended: AtomicBool::new(false),
        events: events_tx.clone(),
    });
    let observed_store = directory.store(Arc::new(ObservedDirectory {
        inner: open_private_dir(&directory.0).unwrap(),
        observation: observation.clone(),
    }));
    let inbox = ExternalInbox::new(observed_store, journal_id(), producer());
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let path = directory.0.clone();
    let owner = std::thread::spawn(move || {
        let private = PrivateStore::new(open_private_dir(&path).unwrap());
        let name = LeafName::new(format!(
            "journal-{}.lock",
            ContentHash::of(journal_id().as_str().as_bytes())
        ))
        .unwrap();
        let lock = block_on(private.lock(
            &name,
            Duration::ZERO,
            &SystemClock::new(),
            &BlockingTimer,
            &CancelToken::new(),
        ))
        .unwrap();
        ready_tx.send(()).unwrap();
        let released = release_rx.recv_timeout(WAIT);
        drop(lock);
        if released.is_err() {
            let _ = events_tx.unbounded_send(Event::OwnerTimedOut);
        }
        released
    });
    ready_rx
        .recv_timeout(WAIT)
        .expect("actual native owner acquired its lock");
    let sibling_progressed = AtomicBool::new(false);
    let (registration, ()) = block_on(futures_util::future::join(inbox.register(&claim, operation()), async {
        match events.next().await.expect("actual contention or finite owner timeout") {
            Event::Contended => {
                sibling_progressed.store(true, Ordering::SeqCst);
                release_tx.send(()).expect("release actual owner after observed false");
            }
            Event::OwnerTimedOut => {
                panic!("native owner timed out without same-executor sibling progress")
            }
        }
    }));
    owner
        .join()
        .expect("owned native lock thread exited")
        .expect("timeout fallback cannot establish success");
    assert!(observation.contended.load(Ordering::SeqCst));
    assert!(sibling_progressed.load(Ordering::SeqCst));
    eprintln!(
        "HYD_REGISTER_CONTENTION actual_false={} sibling_progressed={} owner_joined_without_timeout=true",
        observation.contended.load(Ordering::SeqCst),
        sibling_progressed.load(Ordering::SeqCst)
    );
    assert_eq!(
        registration,
        Ok(()),
        "actual contention must retain the admitted registration"
    );
    block_on(async {
        let registered = store.load(&journal_id(), LoadBounds::default()).await.unwrap();
        assert_eq!(registered.events.len(), prefix.events.len() + 1);
        let journal = Journal::open(store.clone(), journal_id()).await.unwrap();
        assert_eq!(journal.state().external_operations().len(), 1);
        let exact = &journal.state().external_operations()[0];
        assert_eq!(exact.registration(), &operation());
        assert_eq!(exact.producer(), &producer());
        inbox.register(&claim, operation()).await.unwrap();
        assert_eq!(
            store.load(&journal_id(), LoadBounds::default()).await.unwrap(),
            registered
        );
        let successor = store
            .claim(directory.request("successor", Some(claim.epoch())))
            .await
            .unwrap();
        assert_eq!(
            inbox.register(&claim, operation()).await,
            Err(ExternalWorkError::Authority(HandoffError::Fenced))
        );
        assert_eq!(store.check(&successor), Ok(()));
    });
}

#[async_trait::async_trait]
impl PrivateDirHandle for ObservedDirectory {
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
                    observation: self.observation.clone(),
                }) as Box<dyn PrivateFileHandle>),
                Opened::Created(inner) => Opened::Created(Box::new(ObservedFile {
                    inner,
                    observation: self.observation.clone(),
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
        self.inner.rename_child(from, to).await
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
    observation: Arc<Observation>,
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
        if matches!(result, Ok(false)) && !self.observation.contended.swap(true, Ordering::SeqCst) {
            let _ = self.observation.events.unbounded_send(Event::Contended);
        }
        result
    }
    fn unlock(&self) {
        self.inner.unlock();
    }
}

#[path = "external_inbox_dispatch_contention.rs"]
mod dispatch_contention_tests;

#[path = "external_inbox_dispatch_repeated_confirmation.rs"]
mod dispatch_repeated_confirmation_tests;
