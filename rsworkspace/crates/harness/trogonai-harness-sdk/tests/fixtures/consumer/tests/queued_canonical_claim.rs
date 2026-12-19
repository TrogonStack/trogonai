//! Fresh-process durable intake over the real native SDK and journal.

#[path = "support/queued_intake.rs"]
mod intake;
use intake::*;

#[test]
#[ignore = "owned child selected by the public native persistence tests"]
fn completed_session_child() {
    completed_session_child_main();
}

#[path = "support/queued_canonical_files.rs"]
mod canonical_files;

use std::rc::Rc;
use std::sync::Mutex;
use trogonai_harness_acp::embedding::{ModelPreferences, SessionRuntime};
use trogonai_harness_acp::jsonrpc::FrameSink;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ServerHost, ServerState};
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionBackend, WasmSessionStore,
};
use trogonai_harness_acp::worker_handoff::WorkerAuthority;
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::handoff::{RecoveryLimit, WorkerId};
use trogonai_harness_host::memory::{FixedEntropy, OfflineTransport};
use trogonai_harness_host::{
    CancelToken, Clock, NoEnvironment, NoSecretStore, NoUrlOpener, Timer, Tracer,
};
use trogonai_harness_host_native::SystemClock;
use trogonai_harness_session::durable_state::{
    DecodeLimits, DurableSessionPreferences, DurableSessionState,
};
use trogonai_harness_session::durable_state_codec::{decode_state, encode_state};
use trogonai_harness_session::native_embed::{
    NativeEmbedSessionStore, NativeEmbedSessionStoreError,
};
use trogonai_harness_session::store_types::MAX_SESSION_BYTES;
use trogonai_harness_tooling::{
    OutputLimit, Progress, ProviderRequest as SearchRequest, ProviderResponse, ReadOnlyTools,
    SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::{ProviderId, UnixMillis};

#[derive(Clone)]
struct BridgeStore {
    native: NativeEmbedSessionStore,
    workspace: PathBuf,
    reads: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
}

fn bridge_store_error(error: NativeEmbedSessionStoreError) -> StoreError {
    match error {
        NativeEmbedSessionStoreError::Unavailable => StoreError::Unavailable,
        NativeEmbedSessionStoreError::TooLarge => StoreError::TooLarge,
        NativeEmbedSessionStoreError::RevisionConflict => StoreError::RevisionConflict,
        NativeEmbedSessionStoreError::InvalidSessionId => StoreError::InvalidSessionId,
        NativeEmbedSessionStoreError::Malformed
        | NativeEmbedSessionStoreError::MigrationRequired => StoreError::InvalidDurableState,
    }
}

impl BridgeStore {
    fn new(fixture: &Fixture) -> Self {
        Self {
            native: canonical_fixture_store(fixture),
            workspace: fixture.workspace(),
            reads: Arc::new(AtomicUsize::new(0)),
            writes: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait(?Send)]
impl WasmSessionStore for BridgeStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let Some(loaded) = self
            .native
            .load_encoded(id)
            .await
            .map_err(bridge_store_error)?
        else {
            return Ok(None);
        };
        if loaded.value.len() > MAX_SESSION_BYTES {
            return Err(StoreError::TooLarge);
        }
        let text = std::str::from_utf8(&loaded.value).map_err(|_| StoreError::InvalidUtf8)?;
        let state = decode_state(
            text,
            DecodeLimits {
                max_history_turns: MAX_SESSION_BYTES,
                max_value_bytes: MAX_SESSION_BYTES,
            },
        )
        .map_err(|_| StoreError::InvalidDurableState)?;
        if &state.id != id {
            return Err(StoreError::InvalidSessionId);
        }
        if state.workspace_root.as_path() != self.workspace.as_path()
            || state.preferences != DurableSessionPreferences::new(ModelId::new("gpt-4").unwrap())
        {
            return Err(StoreError::InvalidDurableState);
        }
        Ok(Some(StoredSession {
            state,
            revision: loaded.revision.to_string(),
        }))
    }
    async fn commit(
        &self,
        state: &DurableSessionState,
        expected: Option<&str>,
    ) -> Result<String, StoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        let expected = match expected {
            None => None,
            Some(value) => Some(ContentHash::parse(value).ok_or(StoreError::InvalidRevision)?),
        };
        let mut text = String::new();
        encode_state(&mut text, state).map_err(|_| StoreError::InvalidDurableState)?;
        if text.len() > MAX_SESSION_BYTES {
            return Err(StoreError::TooLarge);
        }
        let restored = decode_state(
            &text,
            DecodeLimits {
                max_history_turns: MAX_SESSION_BYTES,
                max_value_bytes: MAX_SESSION_BYTES,
            },
        )
        .map_err(|_| StoreError::InvalidDurableState)?;
        if restored != *state {
            return Err(StoreError::InvalidDurableState);
        }
        self.native
            .commit_encoded(text.as_bytes(), expected.as_ref())
            .await
            .map(|revision| revision.to_string())
            .map_err(bridge_store_error)
    }
    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        self.native
            .list()
            .await
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|entry| SessionEntry {
                        id: entry.id,
                        updated_at: entry.updated_at,
                    })
                    .collect()
            })
            .map_err(bridge_store_error)
    }
    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        self.native.remove(id).await.map_err(bridge_store_error)
    }
}

struct BridgeFrames;
impl FrameSink for BridgeFrames {
    fn send(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}
struct BridgeTimer;
#[async_trait]
impl Timer for BridgeTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }
}
#[derive(Default)]
struct BridgeNoSearch(WebSearchPolicy);
#[async_trait]
impl SearchProvider for BridgeNoSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }
    async fn execute(
        &self,
        _: SearchRequest,
        _: &mut (dyn for<'a> FnMut(Progress<'a>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

fn bridge_state(
    fixture: &Fixture,
    model: Arc<Provider>,
    clock: Arc<SystemClock>,
) -> ServerState<OfflineTransport> {
    let timer: Arc<dyn Timer> = Arc::new(BridgeTimer);
    let files = Arc::new(canonical_files::ReadOnlyFiles::new(fixture.workspace()));
    let platform = trogonai::Host::builder(
        trogonai_harness_host::Capabilities::SANDBOXED,
        clock.clone(),
        files.clone(),
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_working_directory(fixture.workspace())
    .build();
    let resolved = ResolvedCredential::unresolved();
    let mut config = LaunchConfig::new(
        ModelId::new("gpt-4").unwrap(),
        MaxAgentSteps::from_count(64),
        0,
        ChatUrl::default(),
        "/models",
        GatewayProvider::new(OfflineTransport, resolved.clone()),
        Box::new(NoSecretStore),
        PromptPolicy::new(""),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        trogonai_harness_tooling::builtin_mode_set(ReadOnlyTools::none()),
        200,
        1024 * 1024,
        2000,
        4096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        64,
    )
    .with_stream_provider(model)
    .with_model_override(ModelId::new("gpt-4").unwrap())
    .with_workspace_root_override(fixture.workspace())
    .with_allow_acp_mcp(false);
    config.provider_override = Some(ProviderId::Gateway);
    config.permission_override = Some(trogonai::PermissionMode::Auto);
    config.allow_native_tools = false;
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: Arc::new(FixedEntropy::repeating(31usize.to_le_bytes())),
        files,
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(BridgeNoSearch::default()),
        log_options: trogonai_harness_session::log::Options::default(),
        platform,
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock,
            timer,
            trogonai_harness_acp::server::current_target_os(),
        )),
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    };
    ServerState::new_with_resolved_credential(config, Box::new(BridgeFrames), host, resolved)
}

struct CanonicalClaimFixture {
    fixture: Fixture,
    id: SessionId,
    clock: Arc<SystemClock>,
    native: Arc<trogonai_harness_host_native::durable_journal::DurableJournalStore>,
    canonical: DurableSessionState,
    request: ClaimRequest,
}
impl CanonicalClaimFixture {
    fn new() -> Self {
        use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
        let (fixture, id) = admitted_cold_fixture();
        let canonical = guard_canonical_state(&fixture, &id);
        assert_eq!(canonical.history.context_start(), 0);
        assert!(!canonical.history.turns().is_empty() && canonical.recovery_checkpoint.is_none());
        let clock = Arc::new(SystemClock::new());
        let native = Self::native(&fixture, clock.clone());
        let journal = JournalId::new(id.as_str()).unwrap();
        let forbidden = Provider::new(ProviderMode::Forbid, &fixture.0);
        let system = configured(
            &fixture.workspace(),
            &fixture.state(),
            forbidden.clone(),
            true,
        );
        let queue = bounded(system.intake(
            &id,
            trogonai::JournalCapability::admitted(id.clone(), journal.clone(), native.clone()),
        ))
        .unwrap();
        let input = trogonai::QueuedInputId::new("canonical-claim-pending-input").unwrap();
        let acknowledgement = bounded(queue.enqueue(
            input.clone(),
            "retain this input until an explicit current worker executes it",
        ))
        .unwrap();
        assert_eq!(acknowledgement.session, id);
        assert_eq!(acknowledgement.input, input);
        let mut seeded = bounded(Journal::open(native.clone(), journal.clone())).unwrap();
        bounded(seeded.append(JournalEvent::HistoryReplaced(
            canonical.history.turns().to_vec(),
        )))
        .unwrap();
        assert!(
            seeded.state().authenticates_history(
                canonical.history.turns(),
                canonical.history.context_start()
            )
        );
        assert_eq!(seeded.state().history(), canonical.history.turns());
        assert_eq!(seeded.state().pending_inputs().count(), 1);
        assert_eq!(
            seeded.state().pending_inputs().next().unwrap().input.id,
            input
        );
        assert_eq!(forbidden.calls(), 0);
        let request = ClaimRequest {
            journal_id: journal,
            worker: WorkerId::new("canonical-claim-first-worker").unwrap(),
            predecessor: None,
            deadline: UnixMillis::from_system_time(clock.now() + Duration::from_secs(60)).unwrap(),
            recovery_limit: RecoveryLimit::new(4).unwrap(),
        };
        Self {
            fixture,
            id,
            clock,
            native,
            canonical,
            request,
        }
    }
    fn native(
        fixture: &Fixture,
        clock: Arc<SystemClock>,
    ) -> Arc<trogonai_harness_host_native::durable_journal::DurableJournalStore> {
        Arc::new(
            trogonai_harness_host_native::durable_journal::DurableJournalStore::new(
                trogonai_harness_host::PrivateStore::new(
                    trogonai_harness_host_native::private_state::open_private_dir(
                        &fixture.0.join("journal"),
                    )
                    .unwrap(),
                ),
                clock,
                Arc::new(trogonai_harness_host_native::BlockingTimer),
                CancelToken::new(),
                trogonai_harness_host_native::durable_journal::DurableJournalLimits::new(
                    1024 * 1024,
                    Duration::from_secs(2),
                )
                .unwrap(),
            )
            .unwrap(),
        )
    }
}

#[test]
fn current_claim_opens_matching_nonempty_canonical_base_without_execution() {
    use trogonai_harness_agent::portable_journal::JournalError;
    let owned = CanonicalClaimFixture::new();
    let claim = bounded(owned.native.claim(owned.request.clone())).unwrap();
    WorkerAuthority::new(owned.native.clone(), claim.clone())
        .unwrap()
        .check()
        .unwrap();
    let forged = WorkerClaim::confirmed(owned.request.clone(), claim.epoch().successor().unwrap());
    assert!(matches!(
        WorkerAuthority::new(owned.native.clone(), forged),
        Err(HandoffError::Fenced)
    ));
    let before = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    let canonical_before = metadata_witness(&owned.fixture.state());
    let workspace_before = metadata_witness(&owned.fixture.workspace());
    let store = BridgeStore::new(&owned.fixture);
    let model = Provider::new(ProviderMode::Forbid, &owned.fixture.0);
    println!("SDK_CANONICAL_CLAIM_PREREQUISITES_VERIFIED");
    let opened = bounded(SessionRuntime::open_for_claim(
        bridge_state(&owned.fixture, model.clone(), owned.clock.clone()),
        Rc::new(WasmSessionBackend::new(store.clone())),
        Rc::new(AcpPromptHandler),
        &ModelPreferences::default(),
        owned.id.clone(),
        owned.native.clone(),
        claim.clone(),
    ));
    assert_eq!(
        store.reads.load(Ordering::SeqCst),
        1,
        "actual native canonical record was loaded exactly once"
    );
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls(), 0);
    assert_eq!(metadata_witness(&owned.fixture.state()), canonical_before);
    assert_eq!(
        metadata_witness(&owned.fixture.workspace()),
        workspace_before
    );
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before
    );
    println!("SDK_CANONICAL_CLAIM_NO_EXECUTION_WITNESSES_VERIFIED");
    let runtime = match opened {
        Ok(runtime) => runtime,
        Err(error) => {
            assert_eq!(
                error,
                JournalError::Invalid.to_string(),
                "unexpected setup/constructor refusal is not the bridge RED"
            );
            panic!("SDK_CANONICAL_CLAIM_EXPECTED_MATCHING_BASE_BRIDGE: {error}");
        }
    };
    assert_eq!(runtime.id(), &owned.id);
    let restored = bounded(runtime.journal_state()).unwrap();
    assert_eq!(restored.history(), owned.canonical.history.turns());
    assert_eq!(
        restored.context_history_start(),
        owned.canonical.history.context_start()
    );
    assert_eq!(restored.pending_inputs().count(), 1);
    assert_eq!(model.calls(), 0);
    owned.native.check(&claim).unwrap();
}

#[test]
fn generic_attachment_still_refuses_loaded_nonempty_canonical_history() {
    use trogonai_harness_agent::portable_journal::JournalError;
    let owned = CanonicalClaimFixture::new();
    let store = BridgeStore::new(&owned.fixture);
    let model = Provider::new(ProviderMode::Forbid, &owned.fixture.0);
    let runtime = bounded(SessionRuntime::load_with_preferences(
        bridge_state(&owned.fixture, model.clone(), owned.clock.clone()),
        Rc::new(WasmSessionBackend::new(store.clone())),
        Rc::new(AcpPromptHandler),
        &owned.id,
        &ModelPreferences::default(),
    ))
    .unwrap();
    let before = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    assert!(matches!(
        bounded(runtime.attach_journal(owned.native.clone(), owned.request.journal_id.clone())),
        Err(JournalError::Invalid)
    ));
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before
    );
    assert_eq!(store.reads.load(Ordering::SeqCst), 1);
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls(), 0);
}

async fn lose_actual_claim_reply(
    native: &trogonai_harness_host_native::durable_journal::DurableJournalStore,
    request: ClaimRequest,
    witnessed: &Mutex<Option<WorkerClaim>>,
) -> Result<WorkerClaim, HandoffError> {
    let actual = native.claim(request).await?;
    *witnessed.lock().unwrap() = Some(actual);
    Err(HandoffError::Storage(JournalStoreError::Unavailable))
}

#[test]
fn lost_actual_native_claim_reply_recovers_the_same_host_invocation() {
    let owned = CanonicalClaimFixture::new();
    let witnessed = Mutex::new(None);
    assert!(matches!(
        bounded(lose_actual_claim_reply(
            owned.native.as_ref(),
            owned.request.clone(),
            &witnessed
        )),
        Err(HandoffError::Storage(JournalStoreError::Unavailable))
    ));
    let actual = witnessed.lock().unwrap().clone().unwrap();
    let before = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    let reopened = CanonicalClaimFixture::native(&owned.fixture, owned.clock.clone());
    let recovered = bounded(reopened.claim(owned.request.clone())).unwrap();
    assert_eq!(recovered, actual);
    assert_eq!(
        bounded(reopened.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before
    );
    WorkerAuthority::new(reopened, recovered)
        .unwrap()
        .check()
        .unwrap();
}

#[test]
fn stale_native_claim_is_fenced_before_canonical_load_or_publication() {
    let owned = CanonicalClaimFixture::new();
    let old = bounded(owned.native.claim(owned.request.clone())).unwrap();
    let mut successor = owned.request.clone();
    successor.worker = WorkerId::new("canonical-claim-explicit-successor").unwrap();
    successor.predecessor = Some(old.epoch());
    let current = bounded(owned.native.claim(successor)).unwrap();
    owned.native.check(&current).unwrap();
    let before = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    assert!(matches!(
        bounded(owned.native.append_claimed(
            &old,
            before.cursor,
            b"stale-publication-must-be-fenced"
        )),
        Err(JournalStoreError::Fenced)
    ));
    let store = BridgeStore::new(&owned.fixture);
    let model = Provider::new(ProviderMode::Forbid, &owned.fixture.0);
    let refused = bounded(SessionRuntime::open_for_claim(
        bridge_state(&owned.fixture, model.clone(), owned.clock.clone()),
        Rc::new(WasmSessionBackend::new(store.clone())),
        Rc::new(AcpPromptHandler),
        &ModelPreferences::default(),
        owned.id.clone(),
        owned.native.clone(),
        old,
    ));
    match refused {
        Err(error) => assert_eq!(error, HandoffError::Fenced.to_string()),
        Ok(_) => panic!("stale claim cannot open a canonical runtime"),
    }
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls(), 0);
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before
    );
}

#[test]
fn current_claim_refuses_foreign_history_without_replacing_canonical_base() {
    use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent};
    let owned = CanonicalClaimFixture::new();
    let other = Fixture::new();
    std::fs::write(
        other.workspace().join("proof.txt"),
        format!("{SENTINEL}\nforeign-owned-canonical-proof"),
    )
    .unwrap();
    let other_id = other.create();
    std::fs::remove_file(other.workspace().join("proof.txt")).unwrap();
    child(
        &other,
        "continue",
        Some(&other_id),
        &other.state(),
        &other.workspace(),
    );
    let foreign = guard_canonical_state(&other, &other_id);
    let mut changed = bounded(Journal::open(
        owned.native.clone(),
        owned.request.journal_id.clone(),
    ))
    .unwrap();
    bounded(changed.append(JournalEvent::HistoryReplaced(
        foreign.history.turns().to_vec(),
    )))
    .unwrap();
    assert!(!changed.state().authenticates_history(
        owned.canonical.history.turns(),
        owned.canonical.history.context_start()
    ));
    assert_eq!(changed.state().pending_inputs().count(), 1);
    let claim = bounded(owned.native.claim(owned.request.clone())).unwrap();
    let before = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    let canonical_before = metadata_witness(&owned.fixture.state());
    let store = BridgeStore::new(&owned.fixture);
    let model = Provider::new(ProviderMode::Forbid, &owned.fixture.0);
    let result = bounded(SessionRuntime::open_for_claim(
        bridge_state(&owned.fixture, model.clone(), owned.clock.clone()),
        Rc::new(WasmSessionBackend::new(store.clone())),
        Rc::new(AcpPromptHandler),
        &ModelPreferences::default(),
        owned.id.clone(),
        owned.native.clone(),
        claim,
    ));
    match result {
        Err(error) => assert_eq!(error, JournalError::Invalid.to_string()),
        Ok(_) => panic!("a current claim cannot authenticate foreign canonical history"),
    }
    assert_eq!(store.reads.load(Ordering::SeqCst), 1);
    assert_eq!(store.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls(), 0);
    assert_eq!(metadata_witness(&owned.fixture.state()), canonical_before);
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before
    );
}

const QUEUED_OWNER_TEXT: &str = "retain this input until an explicit current worker executes it";
const QUEUED_OWNER_FINAL: &str = "queued-session-completed-once";

struct QueuedOwnerProvider {
    calls: AtomicUsize,
    models_calls: AtomicUsize,
    proof: PathBuf,
}

#[async_trait]
impl StreamProvider for QueuedOwnerProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        assert_eq!(request.model.as_str(), "gpt-4");
        assert!(request.tools.is_empty(), "this owner cycle grants no tools");
        let messages = conversation(&request);
        assert_eq!(
            messages.len(),
            8,
            "two real completed turns plus one queued user"
        );
        assert_eq!(
            format!("{:?}", &messages[..3]),
            std::fs::read_to_string(&self.proof).unwrap(),
            "the queued worker must retain actual original read evidence"
        );
        assert_eq!(
            messages[4],
            &Message::User {
                content: "Session file evidence from previous tool execution. Re-read stale paths before relying on exact contents:\n- action=read status=success path=proof.txt model_view=full tool=read_file".to_owned(),
                images: Vec::new(),
            }
        );
        assert!(
            matches!(messages[3], Message::Assistant { content: Some(content), tool_calls, .. }
            if content == FIRST_FINAL && tool_calls.is_empty())
        );
        assert!(matches!(messages[5], Message::User { content, images }
            if typed_prompt(content) == SECOND && images.is_empty()));
        assert!(
            matches!(messages[6], Message::Assistant { content: Some(content), tool_calls, .. }
            if content == SECOND_FINAL && tool_calls.is_empty())
        );
        assert!(matches!(messages[7], Message::User { content, images }
            if typed_prompt(content) == QUEUED_OWNER_TEXT && images.is_empty()));
        Ok(text(QUEUED_OWNER_FINAL))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.models_calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![ModelId::new("gpt-4").unwrap()])
    }
}

struct QueuedOwnerSource {
    owned: Rc<CanonicalClaimFixture>,
    model: Arc<QueuedOwnerProvider>,
    canonical: BridgeStore,
    activations: std::cell::Cell<usize>,
    last_claim: std::cell::RefCell<Option<WorkerClaim>>,
}

async fn queued_owner_runtime(
    owned: &CanonicalClaimFixture,
    model: Arc<QueuedOwnerProvider>,
    canonical: BridgeStore,
    claim: WorkerClaim,
) -> Result<SessionRuntime<OfflineTransport>, String> {
    let mut state = bridge_state(
        &owned.fixture,
        Provider::new(ProviderMode::Forbid, &owned.fixture.0),
        owned.clock.clone(),
    );
    Rc::get_mut(&mut state.cfg).unwrap().stream_provider = Some(model);
    SessionRuntime::open_for_claim(
        state,
        Rc::new(WasmSessionBackend::new(canonical)),
        Rc::new(AcpPromptHandler),
        &ModelPreferences::default(),
        owned.id.clone(),
        owned.native.clone(),
        claim,
    )
    .await
}

#[async_trait(?Send)]
impl trogonai_harness_acp::worker_scheduler::WorkerActivationSource<OfflineTransport>
    for QueuedOwnerSource
{
    async fn activate(
        &self,
        binding: &trogonai_harness_acp::worker_scheduler::WorkerBinding,
    ) -> Result<
        trogonai_harness_acp::worker_handoff::WorkerSession<OfflineTransport>,
        trogonai_harness_acp::worker_handoff::WorkerError,
    > {
        use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerSession};
        self.activations.set(self.activations.get() + 1);
        assert_eq!(binding.session, self.owned.id);
        assert_eq!(binding.journal, self.owned.request.journal_id);
        let claim = self.owned.native.claim(self.owned.request.clone()).await?;
        WorkerAuthority::new(self.owned.native.clone(), claim.clone())?.check()?;
        self.last_claim.replace(Some(claim.clone()));
        let acknowledged = self
            .owned
            .native
            .load(&binding.journal, guard_bounds())
            .await
            .unwrap();
        let canonical_before = metadata_witness(&self.owned.fixture.state());
        let workspace_before = metadata_witness(&self.owned.fixture.workspace());
        let runtime = queued_owner_runtime(
            &self.owned,
            self.model.clone(),
            self.canonical.clone(),
            claim.clone(),
        )
        .await
        .map_err(WorkerError::Admission)?;
        let retained = runtime.journal_state().await.unwrap();
        assert_eq!(retained.history(), self.owned.canonical.history.turns());
        assert!(retained.open_turn().is_none());
        assert_eq!(retained.pending_inputs().count(), 1);
        assert_eq!(self.canonical.reads.load(Ordering::SeqCst), 1);
        assert_eq!(self.canonical.writes.load(Ordering::SeqCst), 0);
        assert_eq!(self.model.calls.load(Ordering::SeqCst), 0);
        assert_eq!(self.model.models_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            metadata_witness(&self.owned.fixture.state()),
            canonical_before
        );
        assert_eq!(
            metadata_witness(&self.owned.fixture.workspace()),
            workspace_before
        );
        assert_eq!(
            self.owned
                .native
                .load(&binding.journal, guard_bounds())
                .await
                .unwrap(),
            acknowledged
        );
        println!("SDK_QUEUED_OWNER_REAL_CANONICAL_CLAIM_READY");
        let result = WorkerSession::claim(
            runtime,
            self.owned.native.clone(),
            self.owned.request.clone(),
        )
        .await;
        assert_eq!(self.canonical.writes.load(Ordering::SeqCst), 0);
        assert_eq!(self.model.calls.load(Ordering::SeqCst), 0);
        assert_eq!(self.model.models_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            metadata_witness(&self.owned.fixture.state()),
            canonical_before
        );
        assert_eq!(
            metadata_witness(&self.owned.fixture.workspace()),
            workspace_before
        );
        assert_eq!(
            self.owned
                .native
                .load(&binding.journal, guard_bounds())
                .await
                .unwrap(),
            acknowledged
        );
        if let Ok(worker) = &result {
            assert_eq!(
                worker.claim_receipt(),
                &claim,
                "idempotent actual host claim retry"
            );
        }
        println!("SDK_QUEUED_OWNER_ADOPTION_NO_EXECUTION_WITNESSES_VERIFIED");
        result
    }
}

#[test]
fn an_sdk_acknowledged_input_runs_once_through_the_actual_session_host() {
    use trogonai_harness_acp::session_host::{SessionHost, SessionHostError};
    use trogonai_harness_acp::worker_handoff::WorkerError;
    use trogonai_harness_acp::worker_scheduler::{SchedulerBounds, SchedulerError, WorkerBinding};
    use trogonai_harness_agent::portable_journal::{InputDisposition, JournalError};
    let mut owned = CanonicalClaimFixture::new();
    assert_eq!(owned.canonical.history.turns().len(), 1);
    let original = owned.canonical.history.turns().to_vec();
    let before_continuation =
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    assert!(!owned.fixture.workspace().join("proof.txt").exists());
    let continued = child(
        &owned.fixture,
        "continue",
        Some(&owned.id),
        &owned.fixture.state(),
        &owned.fixture.workspace(),
    );
    assert!(continued.contains(VERIFIED));
    let canonical = guard_canonical_state(&owned.fixture, &owned.id);
    assert_eq!(canonical.history.turns().len(), 2);
    assert!(canonical.history.turns().starts_with(&original));
    let second = canonical.history.turns().last().unwrap();
    assert_eq!(second.user().unwrap().text, SECOND);
    assert_eq!(second.assistant_text(), Some(SECOND_FINAL));
    assert!(canonical.recovery_checkpoint.is_none());
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before_continuation
    );
    let mut journal = bounded(trogonai_harness_agent::portable_journal::Journal::open(
        owned.native.clone(),
        owned.request.journal_id.clone(),
    ))
    .unwrap();
    let inputs = journal.state().inputs().to_vec();
    assert_eq!(journal.state().pending_inputs().count(), 1);
    assert_eq!(inputs[0].input.id.as_str(), "canonical-claim-pending-input");
    assert_eq!(
        inputs[0].input.text,
        serde_json::to_string(&serde_json::json!([{"type":"text","text":QUEUED_OWNER_TEXT}]))
            .unwrap()
    );
    bounded(journal.append(
        trogonai_harness_agent::portable_journal::JournalEvent::HistoryReplaced(
            canonical.history.turns().to_vec(),
        ),
    ))
    .unwrap();
    assert_eq!(journal.state().inputs(), inputs);
    assert_eq!(journal.state().history(), canonical.history.turns());
    assert!(
        journal
            .state()
            .authenticates_history(canonical.history.turns(), canonical.history.context_start())
    );
    assert!(journal.state().open_turn().is_none());
    assert_eq!(journal.state().pending_inputs().count(), 1);
    drop(journal);
    owned.canonical = canonical;
    println!("SDK_QUEUED_OWNER_ACTUAL_SECOND_CONTINUATION_AND_BASE_VERIFIED");
    let owned = Rc::new(owned);
    let model = Arc::new(QueuedOwnerProvider {
        calls: AtomicUsize::new(0),
        models_calls: AtomicUsize::new(0),
        proof: owned.fixture.0.join("actual-history-prefix.proof"),
    });
    let source = Rc::new(QueuedOwnerSource {
        canonical: BridgeStore::new(&owned.fixture),
        owned: owned.clone(),
        model: model.clone(),
        activations: std::cell::Cell::new(0),
        last_claim: Default::default(),
    });
    let one = std::num::NonZeroUsize::new(1).unwrap();
    let mut host = SessionHost::<OfflineTransport>::new(SchedulerBounds {
        registered_scopes: one,
        ready_scopes: one,
        hint_bytes: std::num::NonZeroUsize::new(4096).unwrap(),
        active_workers: one,
    });
    let binding = WorkerBinding {
        session: owned.id.clone(),
        journal: owned.request.journal_id.clone(),
    };
    let client = host
        .register(binding.clone(), owned.native.clone(), source.clone())
        .unwrap();
    assert_eq!(source.activations.get(), 0);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        bounded(client.reconnect())
            .unwrap()
            .pending_inputs()
            .count(),
        1
    );
    assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 1);
    drop(client);
    println!("SDK_QUEUED_OWNER_ACKNOWLEDGED_INPUT_AND_DETACHED_CLIENT_VERIFIED");
    let completed = match bounded(host.drive_next()) {
        Ok(Some(completed)) => completed,
        Err(SessionHostError::Scheduler(SchedulerError::Worker(WorkerError::Journal(
            JournalError::Invalid,
        )))) => {
            assert_eq!(source.activations.get(), 1);
            assert_eq!(source.canonical.reads.load(Ordering::SeqCst), 1);
            assert_eq!(source.canonical.writes.load(Ordering::SeqCst), 0);
            assert_eq!(model.calls.load(Ordering::SeqCst), 0);
            panic!(
                "SDK_QUEUED_OWNER_EXPECTED_AUTHENTICATED_RUNTIME_ADOPTION: existing WorkerSession::claim rejected its already authenticated canonical journal owner"
            );
        }
        Err(error) => panic!("not the selected owner integration RED: {error:?}"),
        Ok(None) => panic!("actual acknowledged queued work was not discovered"),
    };
    assert_eq!(completed.binding, binding);
    assert_eq!(completed.settlement, Settlement::Completed);
    assert_eq!(source.activations.get(), 1);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    let client = host.attach(&owned.id).unwrap();
    let after = bounded(client.reconnect()).unwrap();
    assert!(after.open_turn().is_none());
    assert_eq!(after.pending_inputs().count(), 0);
    let input = after
        .inputs()
        .iter()
        .find(|input| input.input.id.as_str() == "canonical-claim-pending-input")
        .unwrap();
    assert_eq!(input.disposition, InputDisposition::Placed);
    assert_eq!(
        after.history().len(),
        owned.canonical.history.turns().len() + 1
    );
    assert!(after.history().starts_with(owned.canonical.history.turns()));
    let last = after.history().last().unwrap();
    assert_eq!(last.user().unwrap().text, QUEUED_OWNER_TEXT);
    assert_eq!(last.assistant_text(), Some(QUEUED_OWNER_FINAL));
    let canonical = guard_canonical_state(&owned.fixture, &owned.id);
    assert_eq!(canonical.history.turns(), after.history());
    assert_eq!(
        canonical.history.context_start(),
        after.context_history_start()
    );
    let current = source.last_claim.borrow().clone().unwrap();
    assert_eq!(
        bounded(owned.native.settlement(&current)).unwrap(),
        Some(Settlement::Completed)
    );
    let forbidden = Provider::new(ProviderMode::Forbid, &owned.fixture.0);
    let system = configured(
        &owned.fixture.workspace(),
        &owned.fixture.state(),
        forbidden.clone(),
        true,
    );
    let intake = bounded(system.intake(
        &owned.id,
        trogonai::JournalCapability::admitted(
            owned.id.clone(),
            binding.journal.clone(),
            owned.native.clone(),
        ),
    ))
    .unwrap();
    let before_retry = bounded(owned.native.load(&binding.journal, guard_bounds())).unwrap();
    let ack = bounded(intake.enqueue(
        trogonai::QueuedInputId::new("canonical-claim-pending-input").unwrap(),
        QUEUED_OWNER_TEXT,
    ))
    .unwrap();
    assert_eq!(ack.session, owned.id);
    assert_eq!(ack.input.as_str(), "canonical-claim-pending-input");
    assert_eq!(
        bounded(owned.native.load(&binding.journal, guard_bounds())).unwrap(),
        before_retry
    );
    assert_eq!(bounded(host.rescan()).unwrap().queued_scopes, 0);
    assert!(bounded(host.drive_next()).unwrap().is_none());
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert_eq!(forbidden.calls(), 0);
    assert_eq!(source.activations.get(), 1);
    assert!(!owned.fixture.workspace().join("proof.txt").exists());
    bounded(host.shutdown()).unwrap();
    println!("SDK_QUEUED_OWNER_COMPLETED_ONCE_WITH_EXACT_ACKNOWLEDGED_IDENTITY");
}

#[test]
fn a_cached_runtime_cannot_adopt_a_different_current_claim() {
    use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerSession};
    use trogonai_harness_agent::portable_journal::JournalError;
    let owned = CanonicalClaimFixture::new();
    let model = Arc::new(QueuedOwnerProvider {
        calls: AtomicUsize::new(0),
        models_calls: AtomicUsize::new(0),
        proof: owned.fixture.0.join("actual-history-prefix.proof"),
    });
    let canonical = BridgeStore::new(&owned.fixture);
    let first = bounded(owned.native.claim(owned.request.clone())).unwrap();
    let runtime = bounded(queued_owner_runtime(
        &owned,
        model.clone(),
        canonical.clone(),
        first.clone(),
    ))
    .unwrap();
    assert_eq!(canonical.reads.load(Ordering::SeqCst), 1);
    let mut successor_request = owned.request.clone();
    successor_request.worker = WorkerId::new("queued-owner-current-successor").unwrap();
    successor_request.predecessor = Some(first.epoch());
    let current = bounded(owned.native.claim(successor_request.clone())).unwrap();
    assert_ne!(first, current);
    owned.native.check(&current).unwrap();
    assert_eq!(owned.native.check(&first), Err(HandoffError::Fenced));
    assert_eq!(
        bounded(owned.native.claim(successor_request.clone())).unwrap(),
        current
    );
    let acknowledged =
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    let canonical_before = metadata_witness(&owned.fixture.state());
    let workspace_before = metadata_witness(&owned.fixture.workspace());
    let result = bounded(WorkerSession::claim(
        runtime,
        owned.native.clone(),
        successor_request,
    ));
    assert!(
        matches!(result, Err(WorkerError::Journal(JournalError::Invalid))),
        "a valid current grant cannot silently rebind a runtime authenticated under its predecessor"
    );
    assert_eq!(canonical.reads.load(Ordering::SeqCst), 1);
    assert_eq!(canonical.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert_eq!(model.models_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        acknowledged
    );
    assert_eq!(metadata_witness(&owned.fixture.state()), canonical_before);
    assert_eq!(
        metadata_witness(&owned.fixture.workspace()),
        workspace_before
    );
    owned.native.check(&current).unwrap();
    println!("SDK_QUEUED_OWNER_CURRENT_SUCCESSOR_CANNOT_ADOPT_PREDECESSOR_RUNTIME");
}

#[test]
fn equal_claim_values_from_another_native_store_cannot_adopt_a_cached_runtime() {
    use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerSession};
    use trogonai_harness_agent::portable_journal::{Journal, JournalError, JournalEvent};
    let owned = CanonicalClaimFixture::new();
    let other_root = owned.fixture.0.join("other-actual-native-worker-store");
    private_directory(&other_root);
    private_directory(&other_root.join("journal"));
    let other = Fixture(other_root);
    let other_native = CanonicalClaimFixture::native(&other, owned.clock.clone());
    let baseline = bounded(Journal::open(
        owned.native.clone(),
        owned.request.journal_id.clone(),
    ))
    .unwrap();
    let mut other_journal = bounded(Journal::open(
        other_native.clone(),
        owned.request.journal_id.clone(),
    ))
    .unwrap();
    for input in baseline.state().inputs() {
        bounded(other_journal.append(JournalEvent::InputAccepted(input.input.clone()))).unwrap();
    }
    bounded(other_journal.append(JournalEvent::HistoryReplaced(
        baseline.state().history().to_vec(),
    )))
    .unwrap();
    assert_eq!(baseline.state(), other_journal.state());
    drop((baseline, other_journal));
    let first = bounded(owned.native.claim(owned.request.clone())).unwrap();
    let equal = bounded(other_native.claim(owned.request.clone())).unwrap();
    assert_eq!(
        first, equal,
        "both distinct actual hosts granted equal receipt values"
    );
    assert!(!Arc::ptr_eq(&owned.native, &other_native));
    WorkerAuthority::new(owned.native.clone(), first.clone())
        .unwrap()
        .check()
        .unwrap();
    WorkerAuthority::new(other_native.clone(), equal.clone())
        .unwrap()
        .check()
        .unwrap();
    let model = Arc::new(QueuedOwnerProvider {
        calls: AtomicUsize::new(0),
        models_calls: AtomicUsize::new(0),
        proof: owned.fixture.0.join("actual-history-prefix.proof"),
    });
    let canonical = BridgeStore::new(&owned.fixture);
    let runtime = bounded(queued_owner_runtime(
        &owned,
        model.clone(),
        canonical.clone(),
        first.clone(),
    ))
    .unwrap();
    assert_eq!(canonical.reads.load(Ordering::SeqCst), 1);
    let before_a = bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    let before_b = bounded(other_native.load(&owned.request.journal_id, guard_bounds())).unwrap();
    assert_eq!(
        before_a, before_b,
        "same actual acknowledged journal and epoch values"
    );
    let canonical_before = metadata_witness(&owned.fixture.state());
    let workspace_before = metadata_witness(&owned.fixture.workspace());
    let result = bounded(WorkerSession::claim(
        runtime,
        other_native.clone(),
        owned.request.clone(),
    ));
    assert!(
        matches!(result, Err(WorkerError::Journal(JournalError::Invalid))),
        "equal grant values cannot replace the original admitted store capability"
    );
    assert_eq!(canonical.reads.load(Ordering::SeqCst), 1);
    assert_eq!(canonical.writes.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert_eq!(model.models_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        bounded(owned.native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before_a
    );
    assert_eq!(
        bounded(other_native.load(&owned.request.journal_id, guard_bounds())).unwrap(),
        before_b
    );
    assert_eq!(metadata_witness(&owned.fixture.state()), canonical_before);
    assert_eq!(
        metadata_witness(&owned.fixture.workspace()),
        workspace_before
    );
    WorkerAuthority::new(owned.native.clone(), first)
        .unwrap()
        .check()
        .unwrap();
    WorkerAuthority::new(other_native, equal)
        .unwrap()
        .check()
        .unwrap();
    println!("SDK_QUEUED_OWNER_EQUAL_VALUES_CANNOT_ALIAS_DISTINCT_NATIVE_STORES");
}
