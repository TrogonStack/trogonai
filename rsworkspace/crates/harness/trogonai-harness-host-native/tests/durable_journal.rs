//! Durable receipts through independent admitted native directory handles.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use trogon_std::env::{ReadEnv as _, SystemEnv};

use futures_executor::block_on;
use futures_util::FutureExt as _;
use std::io::BufRead;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::private_state::{
    HostFailureError, LeafName, Mode, Opened, PrivateDirHandle, PrivateFileHandle, PrivateStore, Stat,
};
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock, open_private_dir};
use trogonai_harness_types::{ContentHash, UnixMillis};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

struct NativeDirectory {
    path: PathBuf,
    clock: Arc<SystemClock>,
}

impl NativeDirectory {
    fn new() -> Self {
        let parent = std::fs::canonicalize(std::env::temp_dir()).expect("native temporary root");
        loop {
            let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("trogonai-durable-journal-{}-{sequence}", std::process::id()));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => {
                    return Self {
                        path,
                        clock: Arc::new(SystemClock::new()),
                    };
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("private fixture directory: {error}"),
            }
        }
    }

    fn store(&self) -> DurableJournalStore {
        self.store_with(open_private_dir(&self.path).expect("admitted native directory"))
    }

    fn store_with(&self, root: Arc<dyn PrivateDirHandle>) -> DurableJournalStore {
        DurableJournalStore::new(
            PrivateStore::new(root),
            self.clock.clone(),
            Arc::new(BlockingTimer),
            CancelToken::new(),
            DurableJournalLimits::default(),
        )
        .expect("bounded native journal configuration")
    }

    fn request(
        &self,
        id: &JournalId,
        worker: &str,
        predecessor: Option<trogonai_harness_host::journal::JournalEpoch>,
    ) -> ClaimRequest {
        ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(worker).expect("worker identity"),
            predecessor,
            deadline: UnixMillis::from_system_time(self.clock.now() + Duration::from_secs(60))
                .expect("bounded deadline"),
            recovery_limit: RecoveryLimit::new(3).expect("bounded recovery"),
        }
    }
}

impl Drop for NativeDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            if std::thread::panicking() {
                eprintln!("native journal fixture cleanup failed: {error}");
            } else {
                panic!("native journal fixture cleanup failed: {error}");
            }
        }
    }
}

#[test]
fn acknowledged_prefix_and_exact_retry_survive_checkpoint_and_new_handles() {
    block_on(async {
        let directory = NativeDirectory::new();
        let id = JournalId::new("history").expect("journal identity");
        let first = directory.store();
        let empty = first.load(&id, LoadBounds::default()).await.expect("empty journal");
        let appended = first
            .append(&id, empty.cursor, b"accepted")
            .await
            .expect("native append must acknowledge durable storage");
        assert_eq!(appended, empty.cursor.successor().expect("successor"));
        first
            .checkpoint(&id, appended, b"prefix")
            .await
            .expect("durable checkpoint");
        drop(first);

        let reopened = directory.store();
        let restored = reopened
            .load(&id, LoadBounds::default())
            .await
            .expect("reopened journal");
        assert_eq!(restored.cursor, appended);
        assert_eq!(restored.snapshot.as_deref(), Some(b"prefix".as_slice()));
        assert!(restored.events.is_empty());
        assert_eq!(reopened.append(&id, empty.cursor, b"accepted").await, Ok(appended));
        assert_eq!(
            reopened.append(&id, empty.cursor, b"different").await,
            Err(JournalStoreError::ConflictingAppend)
        );
        let tail = reopened
            .append(&id, appended, b"tail")
            .await
            .expect("acknowledged tail");
        drop(reopened);
        let final_load = directory
            .store()
            .load(&id, LoadBounds::default())
            .await
            .expect("new handle");
        assert_eq!(final_load.cursor, tail);
        assert_eq!(final_load.snapshot.as_deref(), Some(b"prefix".as_slice()));
        assert_eq!(final_load.events, [b"tail".to_vec()]);
    });
}

#[test]
fn takeover_and_invocation_receipts_survive_independent_native_handles() {
    block_on(async {
        let directory = NativeDirectory::new();
        let id = JournalId::new("claims").expect("journal identity");
        let first_store = directory.store();
        let request = directory.request(&id, "first", None);
        let first = first_store.claim(request.clone()).await.expect("durable worker claim");
        first_store.start(&first).await.expect("durable execution admission");
        drop(first_store);

        let restarted = directory.store();
        assert_eq!(restarted.claim(request).await, Ok(first.clone()));
        assert_eq!(restarted.start(&first).await, Err(HandoffError::AlreadyRunning));
        restarted
            .settle(&first, Settlement::EngineStopped)
            .await
            .expect("durable settlement");
        let previous = restarted
            .load(&id, LoadBounds::default())
            .await
            .expect("current prefix");
        let successor = restarted
            .claim(directory.request(&id, "successor", Some(first.epoch())))
            .await
            .expect("successor claim");
        assert_ne!(successor.epoch(), first.epoch());
        assert_eq!(restarted.check(&first), Err(HandoffError::Fenced));
        assert_eq!(restarted.check(&successor), Ok(()));
        assert_eq!(
            restarted.append_claimed(&first, previous.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            restarted.checkpoint_claimed(&first, previous.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        assert_eq!(
            restarted.append(&id, previous.cursor, b"stale").await,
            Err(JournalStoreError::Fenced)
        );
        drop(restarted);

        let new_handle = directory.store();
        assert_eq!(new_handle.settlement(&first).await, Ok(Some(Settlement::EngineStopped)));
        assert_eq!(new_handle.check(&first), Err(HandoffError::Fenced));
        assert_eq!(new_handle.check(&successor), Ok(()));
    });
}

#[test]
fn persisted_blobs_are_content_addressed_and_journal_scoped() {
    block_on(async {
        let directory = NativeDirectory::new();
        let id = JournalId::new("artifacts").expect("journal identity");
        let other = JournalId::new("other-artifacts").expect("other journal identity");
        let bytes = b"retained artifact";
        let digest = ContentHash::of(bytes);
        let store = directory.store();
        store
            .put_blob(&id, &digest, bytes)
            .await
            .expect("durable blob acknowledgement");
        drop(store);
        let reopened = directory.store();
        assert_eq!(reopened.get_blob(&id, &digest).await, Ok(Some(bytes.to_vec())));
        assert_eq!(reopened.get_blob(&other, &digest).await, Ok(None));
        assert_eq!(
            reopened.put_blob(&id, &digest, b"changed").await,
            Err(JournalStoreError::Invalid)
        );
    });
}

#[derive(Default)]
struct SyncFaults {
    failures: AtomicUsize,
    syncs: AtomicUsize,
    renames: AtomicUsize,
}

struct FaultyDirectory {
    inner: Arc<dyn PrivateDirHandle>,
    faults: Arc<SyncFaults>,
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
        self.inner.open_or_create_child_file(name, mode).await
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

#[derive(Clone, Copy)]
enum RetryOperation {
    Append,
    Claim,
    Settle,
    RecoveryTarget,
    Blob,
}

#[derive(Debug, PartialEq, Eq)]
enum RetryReceipt {
    Append(JournalCursor),
    Claim(WorkerClaim),
    RecoveryTarget(RecoveryTarget),
    Done,
}

fn storage_failure(error: HandoffError) -> JournalStoreError {
    match error {
        HandoffError::Storage(error) => error,
        other => panic!("unexpected authority refusal in prepared fixture: {other}"),
    }
}

async fn retry_operation(
    store: &DurableJournalStore,
    kind: RetryOperation,
    id: &JournalId,
    cursor: JournalCursor,
    request: &ClaimRequest,
    claim: Option<&WorkerClaim>,
) -> Result<RetryReceipt, JournalStoreError> {
    match kind {
        RetryOperation::Append => store.append(id, cursor, b"accepted").await.map(RetryReceipt::Append),
        RetryOperation::Claim => store
            .claim(request.clone())
            .await
            .map(RetryReceipt::Claim)
            .map_err(storage_failure),
        RetryOperation::Settle => store
            .settle(claim.expect("prepared claim"), Settlement::Completed)
            .await
            .map(|()| RetryReceipt::Done)
            .map_err(storage_failure),
        RetryOperation::RecoveryTarget => store
            .recovery_target(
                claim.expect("prepared claim"),
                RecoveryTarget {
                    turn_id: std::num::NonZeroU64::MIN,
                    input: None,
                },
            )
            .await
            .map(RetryReceipt::RecoveryTarget)
            .map_err(storage_failure),
        RetryOperation::Blob => store
            .put_blob(id, &ContentHash::of(b"artifact"), b"artifact")
            .await
            .map(|()| RetryReceipt::Done),
    }
}

async fn exact_retry_requires_directory_sync(kind: RetryOperation) {
    let directory = NativeDirectory::new();
    let faults = Arc::new(SyncFaults::default());
    let store = || {
        directory.store_with(Arc::new(FaultyDirectory {
            inner: open_private_dir(&directory.path).expect("independent native root"),
            faults: faults.clone(),
        }))
    };
    let id = JournalId::new("uncertain").expect("journal identity");
    let first = store();
    let before = first
        .load(&id, LoadBounds::default())
        .await
        .expect("create stable lock")
        .cursor;
    let request = directory.request(&id, "first", None);
    let claim = if matches!(kind, RetryOperation::Settle | RetryOperation::RecoveryTarget) {
        Some(first.claim(request.clone()).await.expect("prepare claim"))
    } else {
        None
    };
    let expected = match kind {
        RetryOperation::Append => RetryReceipt::Append(before.successor().expect("append cursor")),
        RetryOperation::Claim => RetryReceipt::Claim(WorkerClaim::confirmed(
            request.clone(),
            before.epoch.successor().expect("claim epoch"),
        )),
        RetryOperation::RecoveryTarget => RetryReceipt::RecoveryTarget(RecoveryTarget {
            turn_id: std::num::NonZeroU64::MIN,
            input: None,
        }),
        RetryOperation::Settle | RetryOperation::Blob => RetryReceipt::Done,
    };
    let syncs_before = faults.syncs.load(Ordering::SeqCst);
    let renames_before = faults.renames.load(Ordering::SeqCst);
    faults.failures.store(2, Ordering::SeqCst);
    assert_eq!(
        retry_operation(&first, kind, &id, before, &request, claim.as_ref()).await,
        Err(JournalStoreError::Unavailable)
    );
    assert_eq!(
        faults.renames.load(Ordering::SeqCst),
        renames_before + 1,
        "the injected failure must occur after replacement"
    );
    assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 1);
    drop(first);

    let reopened = store();
    assert_eq!(
        retry_operation(&reopened, kind, &id, before, &request, claim.as_ref()).await,
        Err(JournalStoreError::Unavailable),
        "a visible receipt must not acknowledge durability while directory sync still fails"
    );
    assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 2);
    assert_eq!(
        faults.renames.load(Ordering::SeqCst),
        renames_before + 1,
        "an exact retry must not rewrite the accepted operation"
    );
    assert_eq!(
        retry_operation(&reopened, kind, &id, before, &request, claim.as_ref()).await,
        Ok(expected)
    );
    assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 3);
    assert_eq!(faults.renames.load(Ordering::SeqCst), renames_before + 1);
}

#[test]
fn an_uncertain_append_retry_cannot_succeed_without_a_durable_directory_barrier() {
    block_on(exact_retry_requires_directory_sync(RetryOperation::Append));
}

#[test]
fn an_uncertain_claim_retry_cannot_succeed_without_a_durable_directory_barrier() {
    block_on(exact_retry_requires_directory_sync(RetryOperation::Claim));
}

#[test]
fn an_uncertain_settlement_retry_cannot_succeed_without_a_durable_directory_barrier() {
    block_on(exact_retry_requires_directory_sync(RetryOperation::Settle));
}

#[test]
fn an_uncertain_recovery_target_retry_cannot_succeed_without_a_durable_directory_barrier() {
    block_on(exact_retry_requires_directory_sync(RetryOperation::RecoveryTarget));
}

#[test]
fn an_uncertain_blob_retry_cannot_succeed_without_a_durable_directory_barrier() {
    block_on(exact_retry_requires_directory_sync(RetryOperation::Blob));
}

#[test]
fn an_uncertain_prefix_cannot_be_loaded_without_a_durable_directory_barrier() {
    block_on(async {
        let directory = NativeDirectory::new();
        let faults = Arc::new(SyncFaults::default());
        let store = || {
            directory.store_with(Arc::new(FaultyDirectory {
                inner: open_private_dir(&directory.path).expect("independent native root"),
                faults: faults.clone(),
            }))
        };
        let id = JournalId::new("uncertain-readback").expect("journal identity");
        let first = store();
        let before = first
            .load(&id, LoadBounds::default())
            .await
            .expect("create stable lock before arming fault")
            .cursor;
        let syncs_before = faults.syncs.load(Ordering::SeqCst);
        let renames_before = faults.renames.load(Ordering::SeqCst);
        faults.failures.store(2, Ordering::SeqCst);
        assert_eq!(
            first.append(&id, before, b"accepted").await,
            Err(JournalStoreError::Unavailable)
        );
        assert_eq!(
            faults.renames.load(Ordering::SeqCst),
            renames_before + 1,
            "the write failure must follow the actual data rename"
        );
        assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 1);
        drop(first);

        let reopened = store();
        assert_eq!(
            reopened.load(&id, LoadBounds::default()).await.err(),
            Some(JournalStoreError::Unavailable),
            "readback must not expose an unconfirmed prefix while directory sync still fails"
        );
        assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 2);
        assert_eq!(faults.renames.load(Ordering::SeqCst), renames_before + 1);

        let durable = reopened
            .load(&id, LoadBounds::default())
            .await
            .expect("readback after a successful directory durability barrier");
        assert_eq!(durable.cursor, before.successor().expect("append cursor"));
        assert_eq!(durable.events, vec![b"accepted".to_vec()]);
        assert!(durable.snapshot.is_none());
        assert_eq!(faults.syncs.load(Ordering::SeqCst), syncs_before + 3);
        assert_eq!(
            faults.renames.load(Ordering::SeqCst),
            renames_before + 1,
            "confirming readback must not rewrite or duplicate the accepted prefix"
        );
    });
}

struct ControlledClock {
    millis: AtomicU64,
    started: std::time::Instant,
}

impl Clock for ControlledClock {
    fn now(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_millis(self.millis.load(Ordering::SeqCst))
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}

#[test]
fn an_observed_expiry_cannot_revive_after_clock_rollback_and_reopen() {
    block_on(async {
        let directory = NativeDirectory::new();
        let clock = Arc::new(ControlledClock {
            millis: AtomicU64::new(1_000),
            started: std::time::Instant::now(),
        });
        let store = || {
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&directory.path).expect("independent clock root")),
                clock.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .expect("native authority store")
        };
        let original = store();
        let claim = original
            .claim(ClaimRequest {
                journal_id: JournalId::new("clock").expect("journal identity"),
                worker: WorkerId::new("first").expect("worker identity"),
                predecessor: None,
                deadline: UnixMillis::new(1_500),
                recovery_limit: RecoveryLimit::new(3).expect("recovery bound"),
            })
            .await
            .expect("initial current authority");
        clock.millis.store(2_000, Ordering::SeqCst);
        assert_eq!(original.check(&claim), Err(HandoffError::Deadline));
        drop(original);
        clock.millis.store(1_200, Ordering::SeqCst);
        assert_eq!(
            store().check(&claim),
            Err(HandoffError::Deadline),
            "a failed expiry check must retain its clock high-water across reopen"
        );
    });
}

#[test]
fn a_waiter_for_revocation_also_wakes_at_the_claim_deadline() {
    block_on(async {
        let directory = NativeDirectory::new();
        let clock = Arc::new(ControlledClock {
            millis: AtomicU64::new(1_000),
            started: std::time::Instant::now(),
        });
        let store = DurableJournalStore::new(
            PrivateStore::new(open_private_dir(&directory.path).expect("admitted native directory")),
            clock.clone(),
            Arc::new(BlockingTimer),
            CancelToken::new(),
            DurableJournalLimits::default(),
        )
        .expect("native authority store");
        let claim = store
            .claim(ClaimRequest {
                journal_id: JournalId::new("deadline").expect("journal identity"),
                worker: WorkerId::new("first").expect("worker identity"),
                predecessor: None,
                deadline: UnixMillis::new(1_500),
                recovery_limit: RecoveryLimit::new(3).expect("recovery bound"),
            })
            .await
            .expect("current claim");
        assert_eq!(store.revoked(&claim).now_or_never(), None, "the claim is still current");
        clock.millis.store(1_500, Ordering::SeqCst);
        assert_eq!(store.revoked(&claim).now_or_never(), Some(()));
        assert_eq!(store.check(&claim), Err(HandoffError::Deadline));
    });
}

#[test]
fn native_journal_process_worker() {
    let Some(root) = SystemEnv.var_os("TROGONAI_AGENT_JOURNAL_PROCESS_ROOT") else {
        return;
    };
    let store = DurableJournalStore::new(
        PrivateStore::new(open_private_dir(&PathBuf::from(root)).expect("admitted child root")),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
        DurableJournalLimits::default(),
    )
    .expect("child store");
    block_on(async {
        let id = JournalId::new("process-history").expect("journal identity");
        let before = store.load(&id, LoadBounds::default()).await.expect("child load");
        store
            .append(&id, before.cursor, b"queued-external-delivery")
            .await
            .expect("child durable acknowledgement");
    });
    println!("JOURNAL_ACKNOWLEDGED");
    std::io::stdout().flush().expect("child ready marker");
    loop {
        std::thread::park();
    }
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            if let Err(error) = self.0.kill() {
                eprintln!("native worker cleanup kill failed: {error}");
            }
            if let Err(error) = self.0.wait() {
                eprintln!("native worker cleanup reap failed: {error}");
            }
        }
    }
}

#[test]
fn an_acknowledged_native_prefix_survives_forced_worker_process_loss() {
    let directory = NativeDirectory::new();
    let id = JournalId::new("process-history").expect("journal identity");
    let initial = block_on(directory.store().load(&id, LoadBounds::default()))
        .expect("initial prefix")
        .cursor;
    let mut child = ChildGuard(
        Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "native_journal_process_worker", "--nocapture"])
            .env("TROGONAI_AGENT_JOURNAL_PROCESS_ROOT", &directory.path)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("native worker process"),
    );
    let stdout = child.0.stdout.take().expect("child stdout");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            if line.expect("child output").trim() == "JOURNAL_ACKNOWLEDGED" {
                ready_tx.send(()).expect("parent waits for acknowledgement");
                return;
            }
        }
    });
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("child must acknowledge before forced loss");
    child.0.kill().expect("kill the owned worker after acknowledgement");
    let status = child.0.wait().expect("reap the killed worker");
    assert_eq!(
        status.signal(),
        Some(9),
        "the worker must be killed before orderly teardown"
    );
    reader.join().expect("output observer completed");
    block_on(async {
        let restarted = directory.store();
        let loaded = restarted
            .load(&id, LoadBounds::default())
            .await
            .expect("native reopen after process loss");
        assert_eq!(loaded.cursor, initial.successor().expect("accepted prefix"));
        assert_eq!(loaded.events, [b"queued-external-delivery".to_vec()]);
        assert_eq!(
            restarted.append(&id, initial, b"queued-external-delivery").await,
            Ok(loaded.cursor)
        );
        assert_eq!(
            restarted
                .load(&id, LoadBounds::default())
                .await
                .expect("unchanged prefix")
                .events
                .len(),
            1
        );
    });
}
