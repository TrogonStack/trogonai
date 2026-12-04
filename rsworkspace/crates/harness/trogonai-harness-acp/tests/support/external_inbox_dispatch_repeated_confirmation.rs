use super::*;
use std::future::{Future, poll_fn};
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use trogonai_harness_agent::external_work::{
    DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalTransport, ExternalTransportError,
    RegisteredOperation,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::handoff::{
    ClaimAccess, RecoveryTarget, Settlement, WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest,
    WorkerAdmissionStatus,
};
use trogonai_harness_host::journal::{JournalCursor, JournalId, JournalLoad, JournalStoreError};
use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_host::scope_lifecycle::ScopeStatus;

const SIBLING_ROUNDS: usize = 3;
const FAIL_STOP_ROUNDS: usize = 16;

#[derive(Clone, Copy)]
enum CompletionStyle {
    Pending,
    Ready,
}

#[derive(Debug)]
struct Round {
    generation: usize,
    false_locks: usize,
    dispatch_poll: usize,
    native_polls: usize,
    wrapper_polls: usize,
}

#[derive(Default)]
struct Activity {
    armed: AtomicBool,
    held: AtomicBool,
    generation: AtomicUsize,
    acquisitions: AtomicUsize,
    releases: AtomicUsize,
    false_locks: AtomicUsize,
    last_false_generation: AtomicUsize,
    last_used_false: AtomicUsize,
    invocations: AtomicUsize,
    polls: AtomicUsize,
    future_drops: AtomicUsize,
    attempted_seen: AtomicBool,
    ready_seen: AtomicBool,
    ready_receipt: Mutex<Option<ExternalAcceptance>>,
    arm_after_ready_check: AtomicBool,
    dispatch_polls: AtomicUsize,
    finished: AtomicBool,
    sibling_cancelled: AtomicBool,
    sentinel_fired: AtomicBool,
    active_confirms: AtomicUsize,
    max_active_confirms: AtomicUsize,
    terminal_confirms: AtomicUsize,
    rounds: Mutex<Vec<Round>>,
}

enum OwnerCommand {
    Take(PrivateFileLock),
    Acquire,
    Release,
    Stop,
}

#[derive(Debug)]
struct OwnerState {
    held: bool,
    generation: usize,
}

struct LockControl {
    command: mpsc::Sender<OwnerCommand>,
    acknowledgements: Mutex<mpsc::Receiver<Result<OwnerState, String>>>,
    activity: Arc<Activity>,
}

impl LockControl {
    fn request(&self, command: OwnerCommand, held: bool) {
        self.command
            .send(command)
            .expect("SETUP: actual lock owner receives command");
        let state = self
            .acknowledgements
            .lock()
            .unwrap()
            .recv_timeout(WAIT)
            .expect("SETUP: finite actual lock acknowledgement")
            .expect("SETUP: real native owner operation succeeds");
        assert_eq!(state.held, held, "SETUP: acknowledgement follows actual lock action");
        self.activity.held.store(state.held, Ordering::SeqCst);
        self.activity.generation.store(state.generation, Ordering::SeqCst);
        if held {
            self.activity.acquisitions.fetch_add(1, Ordering::SeqCst);
            self.activity.armed.store(true, Ordering::SeqCst);
        } else {
            self.activity.releases.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn transfer(&self, lock: PrivateFileLock) {
        self.request(OwnerCommand::Take(lock), true);
    }

    fn acquire_after_unlock(&self) {
        self.request(OwnerCommand::Acquire, true);
    }

    fn release(&self) {
        assert!(
            self.activity.held.load(Ordering::SeqCst),
            "SETUP: actual owner held the lock"
        );
        self.request(OwnerCommand::Release, false);
    }
}

struct LockOwner {
    control: Arc<LockControl>,
    thread: Option<std::thread::JoinHandle<Result<(), String>>>,
}

async fn native_lock(path: &Path) -> Result<PrivateFileLock, String> {
    let private = PrivateStore::new(open_private_dir(path).map_err(|error| format!("{error:?}"))?);
    let name = LeafName::new(format!(
        "journal-{}.lock",
        ContentHash::of(journal_id().as_str().as_bytes())
    ))
    .unwrap();
    private
        .lock(
            &name,
            Duration::ZERO,
            &SystemClock::new(),
            &BlockingTimer,
            &CancelToken::new(),
        )
        .await
        .map_err(|error| format!("{error:?}"))
}

impl LockOwner {
    fn start(path: PathBuf, activity: Arc<Activity>) -> Self {
        let (command, commands) = mpsc::channel();
        let (acknowledgements, replies) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut lock = None;
            let mut generation = 0;
            loop {
                let command = commands
                    .recv_timeout(WAIT)
                    .map_err(|error| format!("SETUP: finite owner command: {error:?}"))?;
                let stop = matches!(&command, OwnerCommand::Stop);
                let result = match command {
                    OwnerCommand::Take(value) => {
                        if lock.is_some() {
                            Err("SETUP: lock already held".to_owned())
                        } else {
                            lock = Some(value);
                            generation += 1;
                            Ok(())
                        }
                    }
                    OwnerCommand::Acquire => {
                        if lock.is_some() {
                            Err("SETUP: acquisition while held".to_owned())
                        } else {
                            block_on(native_lock(&path)).map(|value| {
                                lock = Some(value);
                                generation += 1;
                            })
                        }
                    }
                    OwnerCommand::Release => {
                        if let Some(value) = lock.take() {
                            drop(value);
                            Ok(())
                        } else {
                            Err("SETUP: release without actual lock".to_owned())
                        }
                    }
                    OwnerCommand::Stop => {
                        drop(lock.take());
                        Ok(())
                    }
                };
                if let Err(error) = result {
                    let _ = acknowledgements.send(Err(error.clone()));
                    return Err(error);
                }
                acknowledgements
                    .send(Ok(OwnerState {
                        held: lock.is_some(),
                        generation,
                    }))
                    .map_err(|error| format!("SETUP: owner acknowledgement: {error:?}"))?;
                if stop {
                    return Ok(());
                }
            }
        });
        Self {
            control: Arc::new(LockControl {
                command,
                acknowledgements: Mutex::new(replies),
                activity,
            }),
            thread: Some(thread),
        }
    }

    fn finish(mut self) {
        self.control
            .command
            .send(OwnerCommand::Stop)
            .expect("SETUP: owner receives stop");
        let stopped = self
            .control
            .acknowledgements
            .lock()
            .unwrap()
            .recv_timeout(WAIT)
            .expect("SETUP: owner stop acknowledgement")
            .expect("SETUP: owner stopped successfully");
        assert!(!stopped.held);
        self.thread
            .take()
            .unwrap()
            .join()
            .expect("SETUP: owner thread joined")
            .expect("SETUP: owner has no hidden timeout");
    }
}

impl Drop for LockOwner {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.control.command.send(OwnerCommand::Stop);
            let _ = thread.join();
        }
    }
}

struct ActiveConfirmation<'a>(&'a Activity);

impl<'a> ActiveConfirmation<'a> {
    fn enter(activity: &'a Activity) -> Self {
        let active = activity.active_confirms.fetch_add(1, Ordering::SeqCst) + 1;
        activity.max_active_confirms.fetch_max(active, Ordering::SeqCst);
        Self(activity)
    }
}

impl Drop for ActiveConfirmation<'_> {
    fn drop(&mut self) {
        self.0.active_confirms.fetch_sub(1, Ordering::SeqCst);
    }
}

struct RepeatingStore {
    native: Arc<DurableJournalStore>,
    cancel: CancelToken,
    control: Arc<LockControl>,
    events: async_mpsc::UnboundedSender<usize>,
}

impl RepeatingStore {
    async fn confirm_round(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
    ) -> (Result<(), HandoffError>, usize, Option<Round>) {
        let activity = &self.control.activity;
        assert_eq!(
            access,
            ClaimAccess::Execution,
            "SETUP: armed confirmation is execution authority"
        );
        let generation = activity.generation.load(Ordering::SeqCst);
        let false_locks = activity.false_locks.load(Ordering::SeqCst);
        if !self.cancel.is_cancelled() {
            assert_eq!(
                activity.last_false_generation.load(Ordering::SeqCst),
                generation,
                "SETUP: this exact held generation produced an actual false lock"
            );
            assert!(
                false_locks > activity.last_used_false.load(Ordering::SeqCst),
                "SETUP: each armed round observes fresh actual contention"
            );
            activity.last_used_false.store(false_locks, Ordering::SeqCst);
        }
        self.control.release();
        let completed = activity.rounds.lock().unwrap().len();
        if completed + 1 >= FAIL_STOP_ROUNDS && !activity.sibling_cancelled.load(Ordering::SeqCst) {
            activity.sentinel_fired.store(true, Ordering::SeqCst);
            self.cancel.cancel();
        }
        let mut actual = Box::pin(self.native.confirm_claim(claim, access));
        let mut native_polls = 0;
        let mut was_pending = false;
        let result = poll_fn(|context| {
            native_polls += 1;
            let result = actual.as_mut().poll(context);
            was_pending |= result.is_pending();
            result
        })
        .await;
        assert!(
            !was_pending && native_polls == 1,
            "SETUP: real native confirmation did not complete Ready on its first poll"
        );
        if result.is_err() {
            assert!(
                self.cancel.is_cancelled(),
                "SETUP: real native confirmation failed before intended backend cancellation"
            );
            activity.terminal_confirms.fetch_add(1, Ordering::SeqCst);
            return (result, native_polls, None);
        }
        self.control.acquire_after_unlock();
        let round = Round {
            generation,
            false_locks,
            dispatch_poll: activity.dispatch_polls.load(Ordering::SeqCst),
            native_polls,
            wrapper_polls: 0,
        };
        (result, native_polls, Some(round))
    }
}

struct Transport {
    producer: trogonai_harness_agent::external_work::ProducerId,
    store: Arc<DurableJournalStore>,
    claim: WorkerClaim,
    directory: PathBuf,
    style: CompletionStyle,
    control: Arc<LockControl>,
}

fn acceptance() -> ExternalAcceptance {
    ExternalAcceptance {
        producer: producer(),
        operation: operation().id,
        request_digest: operation().request_digest,
        id: ExternalAcceptanceId::new("accepted-retained-dispatch").unwrap(),
    }
}

struct DispatchFuture<'a> {
    transport: &'a Transport,
    pending_lock: Option<PrivateFileLock>,
    started: bool,
    completed: bool,
}

impl Future for DispatchFuture<'_> {
    type Output = Result<ExternalAcceptance, ExternalTransportError>;

    fn poll(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.completed, "a captured Ready transport future cannot be repolled");
        let transport = this.transport;
        let activity = &transport.control.activity;
        activity.polls.fetch_add(1, Ordering::SeqCst);
        if !this.started {
            this.started = true;
            match transport.style {
                CompletionStyle::Pending => {
                    transport.control.transfer(
                        this.pending_lock
                            .take()
                            .expect("async transport setup acquired the actual native lock"),
                    );
                    return Poll::Pending;
                }
                CompletionStyle::Ready => {
                    activity.arm_after_ready_check.store(true, Ordering::SeqCst);
                }
            }
        } else {
            assert_eq!(
                transport.store.check(&transport.claim),
                Ok(()),
                "the retained transport cannot be polled under unconfirmed authority"
            );
        }
        this.completed = true;
        activity.ready_seen.store(true, Ordering::SeqCst);
        let receipt = acceptance();
        *activity.ready_receipt.lock().unwrap() = Some(receipt.clone());
        Poll::Ready(Ok(receipt))
    }
}

impl Drop for DispatchFuture<'_> {
    fn drop(&mut self) {
        self.transport
            .control
            .activity
            .future_drops
            .fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait::async_trait(?Send)]
impl ExternalTransport for Transport {
    fn producer(&self) -> &trogonai_harness_agent::external_work::ProducerId {
        &self.producer
    }

    async fn dispatch(&self, registered: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        assert_eq!(registered, &operation());
        self.control.activity.invocations.fetch_add(1, Ordering::SeqCst);
        let journal = Journal::open(self.store.clone(), journal_id()).await.unwrap();
        let registered = journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| registered.registration() == &operation())
            .expect("the exact operation was durably registered");
        assert_eq!(registered.producer(), &producer());
        assert_eq!(registered.dispatch_state(), DispatchState::Attempted);
        drop(journal);
        self.control.activity.attempted_seen.store(true, Ordering::SeqCst);
        let pending_lock = match self.style {
            CompletionStyle::Pending => Some(
                native_lock(&self.directory)
                    .await
                    .expect("async transport setup acquires the actual native lock"),
            ),
            CompletionStyle::Ready => None,
        };
        DispatchFuture {
            transport: self,
            pending_lock,
            started: false,
            completed: false,
        }
        .await
    }

    async fn lookup(&self, _registered: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        panic!("known accepted dispatch does not reconcile or resend")
    }
}

struct HandoffDirectory {
    inner: Arc<dyn PrivateDirHandle>,
    control: Arc<LockControl>,
}

#[async_trait::async_trait]
impl PrivateDirHandle for HandoffDirectory {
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
                Opened::Existing(inner) => Opened::Existing(Box::new(HandoffFile {
                    inner,
                    control: self.control.clone(),
                }) as Box<dyn PrivateFileHandle>),
                Opened::Created(inner) => Opened::Created(Box::new(HandoffFile {
                    inner,
                    control: self.control.clone(),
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

struct HandoffFile {
    inner: Box<dyn PrivateFileHandle>,
    control: Arc<LockControl>,
}

#[async_trait::async_trait]
impl PrivateFileHandle for HandoffFile {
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
        if matches!(result, Ok(false)) {
            self.control.activity.false_locks.fetch_add(1, Ordering::SeqCst);
        }
        result
    }
    fn unlock(&self) {
        self.inner.unlock();
        if self
            .control
            .activity
            .arm_after_ready_check
            .swap(false, Ordering::SeqCst)
        {
            self.control.acquire_after_unlock();
        }
    }
}

#[async_trait::async_trait]
impl JournalStore for RepeatingStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.native.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.native.append(id, expected, bytes).await
    }
    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.native.checkpoint(id, expected, snapshot).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.native.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.native.get_blob(id, digest).await
    }
}

#[async_trait::async_trait]
impl HandoffStore for RepeatingStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        self.native.scope_status(journal).await
    }
    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.native.prepare_worker_admission(request).await
    }
    async fn admit_worker_admission(&self, receipt: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.native.admit_worker_admission(receipt).await
    }
    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.native.worker_admission(journal, id).await
    }
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.native.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.native.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.native.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let activity = &self.control.activity;
        let before = activity.false_locks.load(Ordering::SeqCst);
        let result = self.native.check(claim);
        if activity.armed.load(Ordering::SeqCst)
            && !self.cancel.is_cancelled()
            && result == Err(HandoffError::Storage(JournalStoreError::Unavailable))
        {
            assert!(
                activity.held.load(Ordering::SeqCst),
                "SETUP: native check contends with acknowledged owner"
            );
            assert!(
                activity.false_locks.load(Ordering::SeqCst) > before,
                "SETUP: native unavailable is observed actual false lock, not injected storage failure"
            );
            activity
                .last_false_generation
                .store(activity.generation.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        result
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.native.check_journal(claim)
    }
    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        if !self.control.activity.armed.load(Ordering::SeqCst) {
            return self.native.confirm_claim(claim, access).await;
        }
        let _active = ActiveConfirmation::enter(&self.control.activity);
        let mut round = Box::pin(self.confirm_round(claim, access));
        let mut wrapper_polls = 0;
        let (result, native_polls, record) = poll_fn(|context| {
            wrapper_polls += 1;
            round.as_mut().poll(context)
        })
        .await;
        assert_eq!(
            wrapper_polls, 1,
            "SETUP: whole real-confirmation/reacquisition wrapper must be first-poll Ready"
        );
        assert_eq!(native_polls, 1);
        if let Some(mut record) = record {
            record.wrapper_polls = wrapper_polls;
            let count = {
                let mut rounds = self.control.activity.rounds.lock().unwrap();
                rounds.push(record);
                rounds.len()
            };
            self.events
                .unbounded_send(count)
                .expect("SETUP: sibling observes completed real round");
        }
        result
    }
    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.native.load_claimed(claim, access, bounds).await
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        self.native.revoked(claim).await;
    }
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.native.recovery_target(claim, proposed).await
    }
    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.native.bound_recovery_target(claim).await
    }
    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.native.settle(claim, outcome).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.native.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.native.append_claimed(claim, expected, event).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.native.checkpoint_claimed(claim, expected, snapshot).await
    }
}

fn backend_store(
    root: Arc<dyn PrivateDirHandle>,
    clock: Arc<SystemClock>,
    cancel: CancelToken,
) -> Arc<DurableJournalStore> {
    Arc::new(
        DurableJournalStore::new(
            PrivateStore::new(root),
            clock,
            Arc::new(BlockingTimer),
            cancel,
            DurableJournalLimits::new(32 * 1024 * 1024, Duration::from_secs(2)).unwrap(),
        )
        .unwrap(),
    )
}

fn repeated_confirmation_cooperates_before_backend_cancellation(style: CompletionStyle) {
    let directory = Directory::new();
    let clock = Arc::new(SystemClock::new());
    let backend_cancel = CancelToken::new();
    let store = backend_store(
        open_private_dir(&directory.0).unwrap(),
        clock.clone(),
        backend_cancel.clone(),
    );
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
        store
            .claim(directory.request("repeated-confirm-original-worker", None))
            .await
            .unwrap()
    });
    let activity = Arc::new(Activity::default());
    let owner = LockOwner::start(directory.0.clone(), activity.clone());
    let actual = Arc::new(HandoffDirectory {
        inner: open_private_dir(&directory.0).unwrap(),
        control: owner.control.clone(),
    });
    let native = backend_store(actual, clock.clone(), backend_cancel.clone());
    let (round_events, mut rounds) = async_mpsc::unbounded();
    let repeated = Arc::new(RepeatingStore {
        native: native.clone(),
        cancel: backend_cancel.clone(),
        control: owner.control.clone(),
        events: round_events,
    });
    let inbox = ExternalInbox::new(repeated, journal_id(), producer());
    block_on(inbox.register(&claim, operation())).expect("SETUP: real registration precedes arming");
    let prefix = block_on(store.load(&journal_id(), LoadBounds::default())).unwrap();
    let transport = Transport {
        producer: producer(),
        store: store.clone(),
        claim: claim.clone(),
        directory: directory.0.clone(),
        style,
        control: owner.control.clone(),
    };
    let operation_id = operation().id;
    let sibling_saw_pending = AtomicBool::new(false);
    let drops_before_cancel = AtomicUsize::new(usize::MAX);
    let dispatch = async {
        let result = inbox.dispatch(&claim, &operation_id, &transport).await;
        activity.finished.store(true, Ordering::SeqCst);
        result
    };
    let mut dispatch = std::pin::pin!(dispatch);
    let work = futures_util::future::join(
        poll_fn(|context| {
            activity.dispatch_polls.fetch_add(1, Ordering::SeqCst);
            dispatch.as_mut().poll(context)
        }),
        async {
            loop {
                let count = rounds.next().await.expect("SETUP: actual confirmation round event");
                if count < SIBLING_ROUNDS {
                    continue;
                }
                assert_eq!(count, SIBLING_ROUNDS, "sibling runs before more real rounds accumulate");
                sibling_saw_pending.store(!activity.finished.load(Ordering::SeqCst), Ordering::SeqCst);
                drops_before_cancel.store(activity.future_drops.load(Ordering::SeqCst), Ordering::SeqCst);
                assert!(activity.held.load(Ordering::SeqCst));
                assert!(
                    !backend_cancel.is_cancelled(),
                    "same-executor sibling beats actual-backend fail-stop sentinel"
                );
                activity.sibling_cancelled.store(true, Ordering::SeqCst);
                backend_cancel.cancel();
                break;
            }
        },
    );
    let (dispatched, ()) = match block_on(futures_util::future::select(
        Box::pin(work),
        Box::pin(BlockingTimer.sleep(WAIT)),
    )) {
        futures_util::future::Either::Left((completed, _)) => completed,
        futures_util::future::Either::Right(((), pending)) => {
            drop(pending);
            panic!("SETUP: unchanged finite fixture guard expired before cooperation proof");
        }
    };
    owner.finish();
    assert!(activity.attempted_seen.load(Ordering::SeqCst));
    assert!(activity.sibling_cancelled.load(Ordering::SeqCst));
    assert!(!activity.sentinel_fired.load(Ordering::SeqCst));
    assert!(sibling_saw_pending.load(Ordering::SeqCst));
    assert!(activity.finished.load(Ordering::SeqCst));
    assert!(backend_cancel.is_cancelled());
    assert_eq!(activity.active_confirms.load(Ordering::SeqCst), 0);
    assert_eq!(activity.max_active_confirms.load(Ordering::SeqCst), 1);
    assert_eq!(activity.terminal_confirms.load(Ordering::SeqCst), 1);
    assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(activity.polls.load(Ordering::SeqCst), 1);
    assert_eq!(activity.future_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        activity.ready_seen.load(Ordering::SeqCst),
        matches!(style, CompletionStyle::Ready)
    );
    let expected_receipt = match style {
        CompletionStyle::Pending => None,
        CompletionStyle::Ready => Some(acceptance()),
    };
    assert_eq!(*activity.ready_receipt.lock().unwrap(), expected_receipt);
    if matches!(style, CompletionStyle::Pending) {
        assert_eq!(drops_before_cancel.load(Ordering::SeqCst), 0);
    }
    let records = activity.rounds.lock().unwrap();
    assert_eq!(records.len(), SIBLING_ROUNDS);
    let mut last_false = 0;
    let mut last_poll = 0;
    for (index, round) in records.iter().enumerate() {
        assert_eq!(round.generation, index + 1);
        assert!(round.false_locks > last_false);
        assert!(
            round.dispatch_poll > last_poll,
            "at most one successful immediate confirmation per dispatch poll"
        );
        assert_eq!(round.native_polls, 1);
        assert_eq!(round.wrapper_polls, 1);
        last_false = round.false_locks;
        last_poll = round.dispatch_poll;
    }
    drop(records);
    assert_eq!(activity.acquisitions.load(Ordering::SeqCst), SIBLING_ROUNDS + 1);
    assert_eq!(activity.releases.load(Ordering::SeqCst), SIBLING_ROUNDS + 1);
    assert!(!activity.held.load(Ordering::SeqCst));
    assert_eq!(
        dispatched,
        Err(ExternalWorkError::Authority(HandoffError::Storage(
            JournalStoreError::Unavailable
        )))
    );
    assert_eq!(
        block_on(native.confirm_claim(&claim, ClaimAccess::Execution)),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    );
    let inspector = backend_store(open_private_dir(&directory.0).unwrap(), clock, CancelToken::new());
    assert_eq!(
        block_on(inspector.confirm_claim(&claim, ClaimAccess::Execution)),
        Ok(())
    );
    assert_eq!(block_on(inspector.settlement(&claim)).unwrap(), None);
    let attempted = block_on(inspector.load(&journal_id(), LoadBounds::default())).unwrap();
    assert_eq!(attempted.events.len(), prefix.events.len() + 1);
    let inspector_inbox = ExternalInbox::new(inspector.clone(), journal_id(), producer());
    assert_eq!(
        block_on(inspector_inbox.dispatch_status(&operation_id)).unwrap(),
        DispatchState::Attempted
    );
    assert_eq!(
        block_on(inspector_inbox.dispatch(&claim, &operation_id, &transport)),
        Err(ExternalWorkError::NeedsReconciliation)
    );
    assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(activity.polls.load(Ordering::SeqCst), 1);
    assert_eq!(
        block_on(inspector.load(&journal_id(), LoadBounds::default())).unwrap(),
        attempted,
        "an actual uncancelled retry cannot append or resend Attempted work"
    );
}

#[test]
fn pending_dispatch_cooperates_between_real_immediate_confirmations_until_backend_cancel() {
    repeated_confirmation_cooperates_before_backend_cancellation(CompletionStyle::Pending);
}

#[test]
fn ready_dispatch_cooperates_between_real_immediate_confirmations_until_backend_cancel() {
    repeated_confirmation_cooperates_before_backend_cancellation(CompletionStyle::Ready);
}
