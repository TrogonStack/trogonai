use super::*;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use trogonai_harness_agent::external_work::{
    DispatchState, ExternalAcceptance, ExternalAcceptanceId, ExternalLookup, ExternalTransport, ExternalTransportError,
    RegisteredOperation,
};
use trogonai_harness_host::private_state::PrivateFileLock;

#[derive(Clone, Copy)]
enum CompletionStyle {
    Pending,
    Ready,
}

#[derive(Default)]
struct Activity {
    invocations: AtomicUsize,
    polls: AtomicUsize,
    future_drops: AtomicUsize,
    attempted_seen: AtomicBool,
    ready_seen: AtomicBool,
    lock_acquired: AtomicBool,
    lock_released: AtomicBool,
    sibling_progressed: AtomicBool,
    drops_before_release: AtomicUsize,
    arm_after_ready_check: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

enum OwnerCommand {
    Take(PrivateFileLock),
    Acquire,
    Stop,
}

struct LockControl {
    command: mpsc::Sender<OwnerCommand>,
    ready: Mutex<mpsc::Receiver<Result<(), String>>>,
    release: mpsc::Sender<()>,
    activity: Arc<Activity>,
}

impl LockControl {
    fn transfer(&self, lock: PrivateFileLock) {
        self.command
            .send(OwnerCommand::Take(lock))
            .expect("owned thread receives the actual acquired native lock");
        self.await_owned();
    }

    fn acquire_after_unlock(&self) {
        self.command
            .send(OwnerCommand::Acquire)
            .expect("owned thread receives native lock handoff");
        self.await_owned();
    }

    fn await_owned(&self) {
        self.ready
            .lock()
            .unwrap()
            .recv_timeout(WAIT)
            .expect("finite actual lock ownership handshake")
            .expect("actual native lock acquired before dispatch continues");
    }

    fn release(&self) {
        self.release
            .send(())
            .expect("actual owner receives release after same-executor progress");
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
    fn start(path: PathBuf, activity: Arc<Activity>, events: async_mpsc::UnboundedSender<Event>) -> Self {
        let (command_tx, command_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let owner_activity = activity.clone();
        let thread = std::thread::spawn(move || {
            let command = match command_rx.recv_timeout(WAIT) {
                Ok(command) => command,
                Err(error) => {
                    let _ = events.unbounded_send(Event::OwnerTimedOut);
                    return Err(format!("lock handoff did not occur: {error:?}"));
                }
            };
            let acquired = match command {
                OwnerCommand::Take(lock) => Ok(lock),
                OwnerCommand::Acquire => block_on(native_lock(&path)),
                OwnerCommand::Stop => return Ok(()),
            };
            let lock = match acquired {
                Ok(lock) => lock,
                Err(error) => {
                    let _ = ready_tx.send(Err(error.clone()));
                    let _ = events.unbounded_send(Event::OwnerTimedOut);
                    return Err(error);
                }
            };
            owner_activity.lock_acquired.store(true, Ordering::SeqCst);
            let _ = ready_tx.send(Ok(()));
            let released = release_rx.recv_timeout(WAIT);
            drop(lock);
            owner_activity.lock_released.store(true, Ordering::SeqCst);
            if let Some(waker) = owner_activity.waker.lock().unwrap().take() {
                waker.wake();
            }
            if let Err(error) = released {
                let _ = events.unbounded_send(Event::OwnerTimedOut);
                return Err(format!("actual lock owner timed out: {error:?}"));
            }
            Ok(())
        });
        Self {
            control: Arc::new(LockControl {
                command: command_tx,
                ready: Mutex::new(ready_rx),
                release: release_tx,
                activity,
            }),
            thread: Some(thread),
        }
    }

    fn finish(mut self) {
        self.thread
            .take()
            .unwrap()
            .join()
            .expect("owned native lock thread exited")
            .expect("timeout fallback cannot establish dispatch success");
    }
}

impl Drop for LockOwner {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = self.control.release.send(());
            let _ = self.control.command.send(OwnerCommand::Stop);
            let _ = thread.join();
        }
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

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.completed, "a captured Ready transport future cannot be repolled");
        let transport = this.transport;
        let activity = &transport.control.activity;
        activity.polls.fetch_add(1, Ordering::SeqCst);
        if !this.started {
            this.started = true;
            match transport.style {
                CompletionStyle::Pending => {
                    *activity.waker.lock().unwrap() = Some(context.waker().clone());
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
        Poll::Ready(Ok(acceptance()))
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
        self.inner.try_lock().await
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

fn retained_dispatch_after_actual_storage_contention(style: CompletionStyle) {
    let directory = Directory::new();
    let (store, claim) = directory.seeded();
    let (events_tx, mut events) = async_mpsc::unbounded();
    let observation = Arc::new(Observation {
        contended: AtomicBool::new(false),
        events: events_tx.clone(),
    });
    let activity = Arc::new(Activity::default());
    let owner = LockOwner::start(directory.0.clone(), activity.clone(), events_tx);
    let observed: Arc<dyn PrivateDirHandle> = Arc::new(ObservedDirectory {
        inner: open_private_dir(&directory.0).unwrap(),
        observation: observation.clone(),
    });
    let actual = match style {
        CompletionStyle::Pending => observed,
        CompletionStyle::Ready => Arc::new(HandoffDirectory {
            inner: observed,
            control: owner.control.clone(),
        }) as Arc<dyn PrivateDirHandle>,
    };
    let inbox = ExternalInbox::new(directory.store(actual), journal_id(), producer());
    block_on(inbox.register(&claim, operation())).expect("real registration precedes dispatch");
    let prefix = block_on(store.load(&journal_id(), LoadBounds::default())).unwrap();
    let transport = Transport {
        producer: producer(),
        store: store.clone(),
        claim: claim.clone(),
        directory: directory.0.clone(),
        style,
        control: owner.control.clone(),
    };
    let (dispatched, ()) = block_on(futures_util::future::join(
        inbox.dispatch(&claim, &operation().id, &transport),
        async {
            match events.next().await.expect("actual contention or finite owner timeout") {
                Event::Contended => {
                    activity.sibling_progressed.store(true, Ordering::SeqCst);
                    activity
                        .drops_before_release
                        .store(activity.future_drops.load(Ordering::SeqCst), Ordering::SeqCst);
                    owner.control.release();
                }
                Event::OwnerTimedOut => {
                    panic!("native owner timeout cannot establish storage retention")
                }
            }
        },
    ));
    owner.finish();
    assert!(observation.contended.load(Ordering::SeqCst));
    assert!(activity.attempted_seen.load(Ordering::SeqCst));
    assert!(activity.lock_acquired.load(Ordering::SeqCst));
    assert!(activity.sibling_progressed.load(Ordering::SeqCst));
    assert!(activity.lock_released.load(Ordering::SeqCst));
    assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(store.check(&claim), Ok(()));
    assert_eq!(
        dispatched,
        Ok(DispatchState::Accepted(acceptance())),
        "actual storage uncertainty must retain the exact future or Ready receipt under the same current claim"
    );
    assert!(activity.ready_seen.load(Ordering::SeqCst));
    assert_eq!(
        activity.polls.load(Ordering::SeqCst),
        match style {
            CompletionStyle::Pending => 2,
            CompletionStyle::Ready => 1,
        },
    );
    if matches!(style, CompletionStyle::Pending) {
        assert_eq!(
            activity.drops_before_release.load(Ordering::SeqCst),
            0,
            "actual contention must not drop the still-pending dispatch future"
        );
    }
    assert_eq!(activity.future_drops.load(Ordering::SeqCst), 1);
    block_on(async {
        assert_eq!(
            inbox.dispatch_status(&operation().id).await.unwrap(),
            DispatchState::Accepted(acceptance())
        );
        let accepted = store.load(&journal_id(), LoadBounds::default()).await.unwrap();
        assert_eq!(accepted.events.len(), prefix.events.len() + 2);
        assert_eq!(
            inbox.dispatch(&claim, &operation().id, &transport).await,
            Ok(DispatchState::Accepted(acceptance()))
        );
        assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.load(&journal_id(), LoadBounds::default()).await.unwrap(),
            accepted,
            "a known receipt retry cannot recreate I/O or append another transition"
        );
    });
}

#[test]
fn dispatch_retains_its_pending_future_across_real_post_poll_storage_contention() {
    retained_dispatch_after_actual_storage_contention(CompletionStyle::Pending);
}

#[test]
fn dispatch_retains_its_ready_receipt_across_real_post_poll_storage_contention() {
    retained_dispatch_after_actual_storage_contention(CompletionStyle::Ready);
}

#[path = "external_inbox_dispatch_terminal.rs"]
mod terminal_controls_tests;
