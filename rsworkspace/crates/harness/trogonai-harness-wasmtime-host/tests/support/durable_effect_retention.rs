use super::*;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use trogonai_harness_host::handoff::{ClaimAccess, HandoffError, RecoveryTarget, Settlement};
use trogonai_harness_host::journal::{JournalCursor, JournalLoad, JournalStoreError};
use trogonai_harness_host::private_state::{LeafName, PrivateFileLock};

#[path = "durable_effect_lock_observer.rs"]
mod lock_observer;
use lock_observer::{AppendGate, Probe};

struct RegistrationStore {
    inner: Arc<DurableJournalStore>,
    gate: Arc<AppendGate>,
    checks: AtomicUsize,
}
#[async_trait]
impl JournalStore for RegistrationStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.inner.load(id, bounds).await
    }
    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.inner.append(id, expected, event).await
    }
    async fn checkpoint(&self, id: &JournalId, expected: JournalCursor, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.checkpoint(id, expected, bytes).await
    }
    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.inner.put_blob(id, digest, bytes).await
    }
    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.inner.get_blob(id, digest).await
    }
}
#[async_trait]
impl HandoffStore for RegistrationStore {
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim(request).await
    }
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.inner.claim_terminal(request).await
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.inner.start(claim).await
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.inner.check(claim)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.checks.fetch_add(1, Ordering::SeqCst);
        self.inner.check_journal(claim)
    }
    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.inner.confirm_claim(claim, access).await
    }
    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        self.inner.load_claimed(claim, access, bounds).await
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        self.inner.revoked(claim).await
    }
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        target: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.inner.recovery_target(claim, target).await
    }
    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.inner.bound_recovery_target(claim).await
    }
    async fn settle(&self, claim: &WorkerClaim, settlement: Settlement) -> Result<(), HandoffError> {
        self.inner.settle(claim, settlement).await
    }
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.inner.settlement(claim).await
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        if !self.gate.entered.load(Ordering::SeqCst) {
            println!(
                "HYD_REGISTRATION_APPEND expected={expected:?}; actual_event_digest={}",
                ContentHash::of(event)
            );
            self.gate.armed.store(true, Ordering::SeqCst);
        }
        let result = self.inner.append_claimed(claim, expected, event).await;
        self.gate.armed.store(false, Ordering::SeqCst);
        result
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.inner.checkpoint_claimed(claim, expected, bytes).await
    }
}

struct OwnedWork {
    gate: Arc<AppendGate>,
    start: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    held: Mutex<Option<PrivateFileLock>>,
    effects: AtomicUsize,
    success_returned: AtomicBool,
    success_false_baseline: AtomicUsize,
    completed: AtomicBool,
    registration: Mutex<Option<Result<(), String>>>,
}
impl OwnedWork {
    fn new() -> Self {
        Self {
            gate: Arc::new(AppendGate::new()),
            start: Mutex::new(None),
            thread: Mutex::new(None),
            held: Mutex::new(None),
            effects: AtomicUsize::new(0),
            success_returned: AtomicBool::new(false),
            success_false_baseline: AtomicUsize::new(0),
            completed: AtomicBool::new(false),
            registration: Mutex::new(None),
        }
    }
    fn release_and_join(&self) {
        if let Some(start) = self.start.lock().unwrap().take() {
            let _ = start.send(());
        }
        self.gate.release();
        self.held.lock().unwrap().take();
        if let Some(thread) = self.thread.lock().unwrap().take() {
            thread
                .join()
                .expect("owned registration worker exits after gate release");
        }
    }
}
impl Drop for OwnedWork {
    fn drop(&mut self) {
        self.release_and_join();
    }
}
struct Cleanup(Arc<OwnedWork>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        self.0.release_and_join();
    }
}

enum Mode {
    Registration {
        store: Arc<RegistrationStore>,
        claim: WorkerClaim,
    },
    Completed {
        path: PathBuf,
    },
}
struct EffectHost {
    activity: Arc<Activity>,
    work: Arc<OwnedWork>,
    probe: Arc<Probe>,
    mode: Mode,
}
impl EffectHost {
    fn baseline(&self) -> ToolHost {
        ToolHost {
            activity: self.activity.clone(),
            registration: None,
        }
    }
}
impl HostPolicy for EffectHost {
    fn config_access(&self) -> Result<(), config_store::ConfigError> {
        self.baseline().config_access()
    }
    fn session_access(&self) -> Result<(), session_store::SessionError> {
        self.baseline().session_access()
    }
    fn history_access(&self) -> Result<(), prompt_history::HistoryError> {
        self.baseline().history_access()
    }
    fn result_store_access(&self) -> Result<(), result_store::ResultStoreError> {
        self.baseline().result_store_access()
    }
    fn workspace_info(&self) -> Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError> {
        self.baseline().workspace_info()
    }
    fn list_tools(&self) -> Result<Vec<host_tools::Definition>, host_tools::ToolError> {
        self.baseline().list_tools()
    }
    fn call_tool_admitted(
        &self,
        request: host_tools::ToolCall,
        context: trogonai_harness_wasmtime_host::HostToolCallContext,
    ) -> BoxFuture<'_, Result<host_tools::ToolResult, host_tools::ToolError>> {
        assert_eq!(request.id, operation().call.id.as_str());
        assert_eq!(request.name, operation().call.name.as_str());
        assert_eq!(request.input_json, ARGUMENTS);
        self.activity.calls.lock().unwrap().push(request.clone());
        *self.activity.token.lock().unwrap() = Some(context.cancel.clone());
        self.activity.live.fetch_add(1, Ordering::SeqCst);
        let pending = Pending(self.activity.clone());
        Box::pin(async move {
            let _pending = pending;
            match &self.mode {
                Mode::Registration { store, claim } => {
                    let store = store.clone();
                    let claim = claim.clone();
                    let work = self.work.clone();
                    let activity = self.activity.clone();
                    let cancel = context.cancel.clone();
                    let (send, receive) = tokio::sync::oneshot::channel();
                    let (start, started) = std::sync::mpsc::channel();
                    *self.work.start.lock().unwrap() = Some(start);
                    let thread = std::thread::spawn(move || {
                        if started.recv_timeout(crate::support::HANG_GUARD).is_err() {
                            *work.registration.lock().unwrap() =
                                Some(Err("test registration start was not released".into()));
                            work.completed.store(true, Ordering::SeqCst);
                            return;
                        }
                        let outcome = futures_executor::block_on(async {
                            let inbox = ExternalInbox::new(store, journal_id(), producer());
                            inbox
                                .register(&claim, operation())
                                .await
                                .map_err(|error| format!("registration: {error:?}"))?;
                            if cancel.is_cancelled() {
                                return Ok(());
                            }
                            let service = RemoteService {
                                activity: activity.clone(),
                                producer: producer(),
                            };
                            let accepted = inbox
                                .dispatch(&claim, &operation().id, &service)
                                .await
                                .map_err(|error| format!("dispatch: {error:?}"))?;
                            assert!(matches!(accepted, DispatchState::Accepted(_)));
                            activity.admitted.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        });
                        *work.registration.lock().unwrap() = Some(outcome.clone());
                        work.completed.store(true, Ordering::SeqCst);
                        let _ = send.send(outcome);
                    });
                    *self.work.thread.lock().unwrap() = Some(thread);
                    receive
                        .await
                        .map_err(|_| host_tools::ToolError::Failed)?
                        .map_err(|_| host_tools::ToolError::Failed)?;
                    futures_util::future::pending().await
                }
                Mode::Completed { path } => {
                    let result = host_tools::ToolResult {
                        call_id: request.id,
                        is_error: false,
                        content: vec![host_tools::RichContent::Text(RESULT.into())],
                        spill: None,
                        touched_paths: Vec::new(),
                        coverage: None,
                        read: None,
                        usage: None,
                        metadata: Vec::new(),
                    };
                    self.work.effects.fetch_add(1, Ordering::SeqCst);
                    let root = PrivateStore::new(open_private_dir(path).unwrap());
                    let leaf = LeafName::new(format!(
                        "journal-{}.lock",
                        ContentHash::of(journal_id().as_str().as_bytes())
                    ))
                    .unwrap();
                    let held = root
                        .lock(
                            &leaf,
                            Duration::from_secs(2),
                            &SystemClock::new(),
                            &BlockingTimer,
                            &context.cancel,
                        )
                        .await
                        .map_err(|_| host_tools::ToolError::Failed)?;
                    *self.work.held.lock().unwrap() = Some(held);
                    self.probe.marker(format_args!("one actual successful host effect and exact result ready; independent native owner lock retained before callback return"));
                    self.work
                        .success_false_baseline
                        .store(self.probe.contentions(), Ordering::SeqCst);
                    self.work.success_returned.store(true, Ordering::SeqCst);
                    Ok(result)
                }
            }
        })
    }
}

fn observed_store(path: &Path, probe: Arc<Probe>) -> StoreFixture {
    StoreFixture::new(PrivateStore::new(lock_observer::wrap(
        open_private_dir(path).unwrap(),
        probe,
    )))
}
async fn harness(policy: EffectHost) -> Harness {
    let (engine, component) = component();
    let activity = policy.activity.clone();
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let host = HostState::with_policy(policy)
        .with_store_scope(scope.clone())
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::SessionStore,
            Capability::PromptHistory,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(support::host_provider_service(Arc::new(Provider(activity.clone()))));
    let mut store = store(engine, host);
    let instance =
        durable_embed::DurableEmbed::instantiate_async(&mut store, component, &durable_embed_linker(engine).unwrap())
            .await
            .unwrap();
    Harness {
        store,
        instance,
        activity,
        scope,
        events: None,
        tool_started: false,
        leave_permission_pending: false,
    }
}

#[derive(Debug)]
struct Snapshot {
    live: usize,
    dropped: usize,
    cancelled: bool,
    requests: usize,
    calls: usize,
    dispatched: usize,
    status: Disposition,
    gate_entered: bool,
    success_returned: bool,
    effects: usize,
}
async fn reached_refusal(
    harness: &mut Harness,
    session: ResourceAny,
    probe: Arc<Probe>,
    work: Arc<OwnedWork>,
) -> Snapshot {
    let agent = harness.instance.trogonstack_trogonai_agent();
    let activity = harness.activity.clone();
    let events = harness.events.as_mut().unwrap();
    let mut baseline = probe.contentions();
    let mut premise_ready = work.gate.entered.load(Ordering::SeqCst);
    tokio::time::timeout(
        crate::support::HANG_GUARD,
        harness.store.run_concurrent(async |accessor| {
            let mut answered = false;
            loop {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, "turn".into())
                    .await
                    .unwrap();
            if !premise_ready
                && (work.gate.entered.load(Ordering::SeqCst)
                    || work.success_returned.load(Ordering::SeqCst))
            {
                baseline = if work.success_returned.load(Ordering::SeqCst) {
                    work.success_false_baseline.load(Ordering::SeqCst)
                } else {
                    probe.contentions()
                };
                premise_ready = true;
                probe.marker(format_args!(
                    "retained native ownership or completed callback observed; require a later actual guest lock refusal"
                ));
            }
            if premise_ready && probe.contentions() > baseline {
                    return Snapshot {
                        live: activity.live.load(Ordering::SeqCst),
                        dropped: activity.dropped.load(Ordering::SeqCst),
                        cancelled: activity
                            .token
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(CancelToken::is_cancelled),
                        requests: activity.requests.lock().unwrap().len(),
                        calls: activity.calls.lock().unwrap().len(),
                        dispatched: activity.remote_dispatches.load(Ordering::SeqCst),
                        status: status.disposition,
                        gate_entered: work.gate.entered.load(Ordering::SeqCst),
                        success_returned: work.success_returned.load(Ordering::SeqCst),
                        effects: work.effects.load(Ordering::SeqCst),
                    };
                }
                while let Ok(event) = events.try_recv() {
                    if let Observation::PermissionRequested(permission) = event.event {
                        assert!(!answered);
                        answered = true;
                        let receipt = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "allow-effect-original".into(),
                                permission.request_id,
                                PermissionChoice::AllowOnce,
                            )
                            .await
                            .unwrap();
                        assert_eq!(receipt.disposition, Disposition::Accepted);
                    }
                }
                assert_eq!(
                    status.disposition,
                    Disposition::Pending,
                    "premise must reach actual guest lock refusal before terminal status"
                );
                tokio::task::yield_now().await;
            }
        }),
    )
    .await
    .expect("bounded actual guest lock refusal premise")
    .unwrap()
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test(flavor = "current_thread")]
async fn actual_registration_lock_contention_keeps_the_admitted_tool_future_and_owner_live() {
    let directory = Directory::new();
    let work = Arc::new(OwnedWork::new());
    let cleanup = Cleanup(work.clone());
    let probe = Arc::new(Probe::new());
    let storage = observed_store(&directory.0, probe.clone());
    let first = claim(storage.as_ref(), None, "first").await;
    let registration_probe = Arc::new(Probe::with_gate(work.gate.clone()));
    let registration = Arc::new(RegistrationStore {
        inner: observed_store(&directory.0, registration_probe.clone()).store,
        gate: work.gate.clone(),
        checks: AtomicUsize::new(0),
    });
    let mut harness = harness(EffectHost {
        activity: Arc::new(Activity::default()),
        work: work.clone(),
        probe: probe.clone(),
        mode: Mode::Registration {
            store: registration,
            claim: first.clone(),
        },
    })
    .await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id, first.clone());
    let worker = harness.attach(session).await.unwrap();
    harness.prompt(session).await;
    harness.pending(session).await;
    work.start
        .lock()
        .unwrap()
        .take()
        .expect("actual callback owns its registration start signal")
        .send(())
        .unwrap();
    tokio::time::timeout(crate::support::HANG_GUARD, async {
        while !work.gate.entered.load(Ordering::SeqCst) {
            assert!(
                !work.completed.load(Ordering::SeqCst),
                "registration must own its actual append lock before guest resumes: {:?}",
                work.registration.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("owned registration thread acquires actual append lock while guest is parked");
    let snapshot = reached_refusal(&mut harness, session, probe.clone(), work.clone()).await;
    probe.dump().unwrap();
    registration_probe.dump().unwrap();
    println!("HYD_REVERSE_SNAPSHOT {snapshot:?}");
    let premise = work.gate.entered.load(Ordering::SeqCst)
        && !work.gate.released.load(Ordering::SeqCst)
        && !work.gate.timed_out.load(Ordering::SeqCst);
    let retained = snapshot.live == 1
        && !snapshot.cancelled
        && snapshot.dropped == 0
        && snapshot.requests == 1
        && snapshot.calls == 1
        && snapshot.dispatched == 0
        && snapshot.status == Disposition::Pending;
    drop(cleanup);
    assert!(
        work.completed.load(Ordering::SeqCst),
        "owned registration thread joined"
    );
    assert!(
        premise && snapshot.gate_entered,
        "semantic reverse RED requires actual armed append lock ownership, no timeout or early release"
    );
    assert!(
        retained,
        "transient registration owner-lock contention cannot cancel/drop the actual pending host future: {snapshot:?}"
    );
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test(flavor = "current_thread")]
async fn completed_host_effect_keeps_its_exact_success_across_real_claim_storage_contention() {
    let directory = Directory::new();
    let work = Arc::new(OwnedWork::new());
    let cleanup = Cleanup(work.clone());
    let probe = Arc::new(Probe::new());
    let storage = observed_store(&directory.0, probe.clone());
    let first = claim(storage.as_ref(), None, "first").await;
    let mut harness = harness(EffectHost {
        activity: Arc::new(Activity::default()),
        work: work.clone(),
        probe: probe.clone(),
        mode: Mode::Completed {
            path: directory.0.clone(),
        },
    })
    .await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id, first.clone());
    let worker = harness.attach(session).await.unwrap();
    harness.prompt(session).await;
    let snapshot = reached_refusal(&mut harness, session, probe.clone(), work.clone()).await;
    probe.dump().unwrap();
    println!("HYD_COMPLETED_SNAPSHOT {snapshot:?}");
    let premise = snapshot.success_returned && snapshot.effects == 1 && work.held.lock().unwrap().is_some();
    let retained =
        !snapshot.cancelled && snapshot.requests == 1 && snapshot.calls == 1 && snapshot.status == Disposition::Pending;
    drop(cleanup);
    assert!(
        premise,
        "completed-effect RED requires one actual successful callback before real lock refusal: {snapshot:?}"
    );
    assert!(
        retained,
        "a known completed effect must retain its exact success during transient authority uncertainty: {snapshot:?}"
    );
    let agent = harness.instance.trogonstack_trogonai_agent();
    tokio::time::timeout(
        crate::support::HANG_GUARD,
        harness.store.run_concurrent(async |accessor| {
            loop {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, "turn".into())
                    .await
                    .unwrap();
                if status.disposition == Disposition::Accepted {
                    break;
                }
                assert_eq!(status.disposition, Disposition::Pending);
                tokio::task::yield_now().await;
            }
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(work.effects.load(Ordering::SeqCst), 1);
    assert_eq!(harness.activity.calls.lock().unwrap().len(), 1);
    {
        let requests = harness.activity.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1].messages.iter().filter(|message|matches!(message,trogonai_harness_types::chat::Message::ToolResult{content,..} if content.as_str()==RESULT)).count(),1);
    }
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}

/// Every authority check is a durable write under the journal lock, so a guest that
/// spends them while it only waits starves the tool's own journal writes.
#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test(flavor = "current_thread")]
async fn a_guest_waiting_for_its_tool_spends_no_authority_checks() {
    const QUIET: Duration = Duration::from_millis(200);
    const WINDOWS: usize = 50;

    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "first").await;
    let counted = Arc::new(RegistrationStore {
        inner: storage.store.clone(),
        gate: Arc::new(AppendGate::new()),
        checks: AtomicUsize::new(0),
    });
    let mut harness = Harness::new(None, false).await;
    let (session, id) = harness.open().await;
    let grant = JournalGrant::new(counted.clone(), harness.scope.clone(), id, journal_id(), first)
        .unwrap()
        .with_wait_context(storage.clock.clone(), storage.timer.clone());
    harness.store.data_mut().grant_durable_journal(grant).unwrap();
    let worker = harness.attach(session).await.unwrap();
    harness.prompt(session).await;
    harness.pending(session).await;

    let spent = harness
        .store
        .run_concurrent(async |_accessor| {
            let mut spent = Vec::new();
            while spent.last() != Some(&0) && spent.len() < WINDOWS {
                let before = counted.checks.load(Ordering::SeqCst);
                tokio::time::sleep(QUIET).await;
                spent.push(counted.checks.load(Ordering::SeqCst) - before);
            }
            spent
        })
        .await
        .unwrap();
    assert_eq!(
        harness.activity.live.load(Ordering::SeqCst),
        1,
        "the tool is still running"
    );
    assert_eq!(
        spent.last(),
        Some(&0),
        "the waiting guest never stopped checking its claim; checks in each {QUIET:?}: {spent:?}"
    );
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}
