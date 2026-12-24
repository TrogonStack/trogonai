#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Host provider authority at the public runtime boundary.

#![cfg(unix)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::Context;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::embedding::{Disposition, ModelPreferences, SessionRuntime, TurnTask};
use trogonai_harness_acp::jsonrpc::FrameSink;
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_acp::server::{ServerHost, ServerState};
use trogonai_harness_acp::wasm_sessions::{
    SessionEntry, StoreError, StoredSession, WasmSessionBackend, WasmSessionStore,
};
use trogonai_harness_agent::checkpoint::{
    recovery_credential_authority_matches, recovery_credential_authority_matches_with_host_provider,
    should_reject_recovery_authority_with_host_provider,
};
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_config::{MaxAgentSteps, PromptPolicy};
use trogonai_harness_contracts::provider::{
    BoundHostProvider, EventStream, HostProviderBinding, ProviderError, ProviderRequest, StreamEvent, StreamProvider,
};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, MemoryFileSystem, OfflineTransport, memory_host};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, NoEnvironment, NoSecretStore, Timer, Tracer};
use trogonai_harness_host_native::durable_journal::{DurableJournalLimits, DurableJournalStore};
use trogonai_harness_host_native::{BlockingTimer, open_private_dir};
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::{RecoveryCheckpoint, RecoveryCheckpointDisposition, parse_turn_authority};
use trogonai_harness_tooling::{
    OutputLimit, Progress, ProviderRequest as SearchRequest, ProviderResponse, ReadOnlyTools, SearchProvider,
    SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{
    ContentHash, CredentialAccountId, CredentialAuthority, CredentialSource, FinishReason, ModelId, ProviderCompletion,
    ProviderId, SessionId, UnixMillis,
};

static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Observations(RefCell<Vec<SessionEvent>>);

impl SessionObserver for Observations {
    fn observe(&self, _: &SessionId, _: trogonai_harness_types::TurnId, event: SessionEvent) {
        self.0.borrow_mut().push(event);
    }
}

fn admitted_a() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(b"host-admitted-service-authority-a"))
}

fn admitted_b() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(b"host-admitted-service-authority-b"))
}

struct Model {
    binding: Option<HostProviderBinding>,
    pending: bool,
    requests: AtomicUsize,
}

impl Model {
    fn new(binding: Option<HostProviderBinding>, pending: bool) -> Arc<Self> {
        Arc::new(Self {
            binding,
            pending,
            requests: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl StreamProvider for Model {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        self.binding
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        assert_eq!(request.model.as_str(), "offline/r-model");
        assert_eq!(self.requests.fetch_add(1, Ordering::SeqCst), 0);
        if self.pending {
            return std::future::pending().await;
        }
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content("fresh-host-result".to_owned())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("fresh-host-result".to_owned()),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![
            ModelId::new("offline/r-model").unwrap(),
            ModelId::new("offline/model-b").unwrap(),
        ])
    }
}

#[derive(Clone, Default)]
struct Sessions(Rc<RefCell<BTreeMap<SessionId, StoredSession>>>);

#[async_trait(?Send)]
impl WasmSessionStore for Sessions {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        Ok(self.0.borrow().get(id).cloned())
    }
    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        let mut values = self.0.borrow_mut();
        let previous = values.get(&state.id);
        if previous.map(|value| value.revision.as_str()) != expected {
            return Err(StoreError::RevisionConflict);
        }
        let revision = previous
            .map(|value| value.revision.parse::<u64>())
            .transpose()
            .map_err(|_| StoreError::InvalidRevision)?
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(StoreError::InvalidRevision)?
            .to_string();
        values.insert(
            state.id.clone(),
            StoredSession {
                state: state.clone(),
                revision: revision.clone(),
            },
        );
        Ok(revision)
    }
    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        Ok(self
            .0
            .borrow()
            .values()
            .map(|value| SessionEntry {
                id: value.state.id.clone(),
                updated_at: value.state.updated_at,
            })
            .collect())
    }
    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        self.0.borrow_mut().remove(id);
        Ok(())
    }
}

struct Sink;
impl FrameSink for Sink {
    fn send(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

struct ParkTimer;
#[async_trait]
impl Timer for ParkTimer {
    async fn sleep(&self, _: Duration) {
        std::future::pending::<()>().await;
    }
}

#[derive(Default)]
struct NoSearch(WebSearchPolicy);
#[async_trait]
impl SearchProvider for NoSearch {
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

fn state(model: Arc<dyn StreamProvider>, route: ProviderId, selected: &str) -> ServerState<OfflineTransport> {
    state_with_credential(model, route, selected, None)
}

fn state_with_credential(
    model: Arc<dyn StreamProvider>,
    route: ProviderId,
    selected: &str,
    fixture_credential: Option<&str>,
) -> ServerState<OfflineTransport> {
    let mut cfg = LaunchConfig::new(
        ModelId::new(selected).unwrap(),
        MaxAgentSteps::from_count(4),
        0,
        ChatUrl::default(),
        "/models",
        GatewayProvider::new(OfflineTransport, ResolvedCredential::unresolved()),
        Box::new(NoSecretStore),
        PromptPolicy::new("Use the admitted host provider."),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        trogonai_harness_tooling::builtin_mode_set(ReadOnlyTools::none()),
        64,
        65_536,
        2_000,
        4_096,
        OutputLimit::DEFAULT,
        OutputLimit::DEFAULT,
        64,
    )
    .with_stream_provider(model)
    .with_model_override(ModelId::new(selected).unwrap())
    .with_workspace_root_override("/".into())
    .with_home_override("/host-provider-fixture-home".into());
    if let Some(credential) = fixture_credential {
        cfg = cfg.with_credential_override(credential);
    }
    cfg.provider_override = Some(route);
    cfg.permission_override = Some(trogonai_harness_contracts::PermissionMode::Auto);
    cfg.allow_acp_mcp = false;
    let clock = Arc::new(FixedClock::new());
    let timer: Arc<dyn Timer> = Arc::new(ParkTimer);
    let host = ServerHost {
        clock: clock.clone(),
        timer: timer.clone(),
        entropy: Arc::new(FixedEntropy::repeating(31usize.to_le_bytes())),
        files: Arc::new(MemoryFileSystem::new()),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(NoSearch::default()),
        log_options: Options::default(),
        platform: memory_host(MemoryFileSystem::new()),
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
    ServerState::new(cfg, Box::new(Sink), host)
}

struct Root {
    path: PathBuf,
    clock: Arc<FixedClock>,
}
impl Root {
    fn new() -> Self {
        let parent = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let path = parent.join(format!(
            "trogonai-provider-authority-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self {
            path,
            clock: Arc::new(FixedClock::new()),
        }
    }
    fn store(&self) -> Arc<DurableJournalStore> {
        Arc::new(
            DurableJournalStore::new(
                PrivateStore::new(open_private_dir(&self.path).unwrap()),
                self.clock.clone(),
                Arc::new(BlockingTimer),
                CancelToken::new(),
                DurableJournalLimits::default(),
            )
            .unwrap(),
        )
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.path).unwrap();
    }
}

fn journal_id() -> JournalId {
    JournalId::new("actual-host-provider-authority").unwrap()
}
fn request(worker: &str, predecessor: Option<trogonai_harness_host::journal::JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: journal_id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::new(4).unwrap(),
    }
}

fn poll_pending(task: &mut TurnTask, model: &Model) {
    let start = Instant::now();
    for _ in 0..4096 {
        let polled = task
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
        assert!(polled.is_pending(), "original actual provider must remain pending");
        if model.requests.load(Ordering::SeqCst) == 1 {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    panic!("bounded real provider admission did not complete");
}

struct Captured {
    root: Root,
    checkpoint: RecoveryCheckpoint,
    session: SessionId,
    claim: Option<WorkerClaim>,
}

async fn capture(binding: Option<HostProviderBinding>, claimed: bool) -> Captured {
    let root = Root::new();
    let model = Model::new(binding, true);
    let weak = Arc::downgrade(&model);
    let runtime = SessionRuntime::open(
        state(model.clone(), ProviderId::Gateway, "offline/r-model"),
        Rc::new(WasmSessionBackend::new(Sessions::default())),
        Rc::new(AcpPromptHandler),
    )
    .await
    .unwrap();
    assert_eq!(model.requests.load(Ordering::SeqCst), 0);
    let session = runtime.id().clone();
    let store = root.store();
    let claim = if claimed {
        let claim = store.claim(request("first", None)).await.unwrap();
        store.start(&claim).await.unwrap();
        runtime
            .attach_confirmed_worker(store.clone(), claim.clone())
            .await
            .unwrap();
        Some(claim)
    } else {
        runtime.attach_journal(store.clone(), journal_id()).await.unwrap();
        None
    };
    let (_, task) = runtime.prompt("original", "Retain this actual model turn.", &[]).await;
    let mut task = task.unwrap();
    poll_pending(&mut task, &model);
    let checkpoint = runtime
        .journal_state()
        .await
        .unwrap()
        .open_turn()
        .unwrap()
        .checkpoint()
        .clone();
    assert_eq!(model.requests.load(Ordering::SeqCst), 1);
    assert!(checkpoint.attempts.outstanding_reservation());
    if let Some(expected) = binding {
        assert_eq!(
            checkpoint.authority.credential_source,
            Some(CredentialSource::HostManaged),
            "actual admitted host-managed model work must capture its explicit binding"
        );
        assert_eq!(
            checkpoint.authority.credential_identity,
            Some(CredentialAuthority::derive_host_provider(expected))
        );
    } else {
        assert_eq!(checkpoint.authority.credential_source, None);
        assert_eq!(checkpoint.authority.credential_identity, None);
    }
    drop(task);
    drop(runtime);
    drop(model);
    drop(store);
    assert!(
        weak.upgrade().is_none(),
        "first runtime/provider must be completely torn down"
    );
    let reopened = Journal::open(root.store(), journal_id()).await.unwrap();
    assert_eq!(
        reopened.state().open_turn().unwrap().checkpoint().authority,
        checkpoint.authority
    );
    drop(reopened);
    Captured {
        root,
        checkpoint,
        session,
        claim,
    }
}

async fn resume(
    captured: &Captured,
    binding: Option<HostProviderBinding>,
    route: ProviderId,
    selected: &str,
    accepted: bool,
) {
    let model = Model::new(binding, false);
    let store = captured.root.store();
    let current = state(model.clone(), route, selected);
    let initialized = Rc::clone(&current.connection);
    let backend = Rc::new(WasmSessionBackend::new(Sessions::default()));
    let runtime = if let Some(previous) = &captured.claim {
        let claim = store.claim(request("fresh", Some(previous.epoch()))).await.unwrap();
        store.start(&claim).await.unwrap();
        SessionRuntime::open_for_claim(
            current,
            backend,
            Rc::new(AcpPromptHandler),
            &ModelPreferences::default(),
            captured.session.clone(),
            store.clone(),
            claim,
        )
        .await
        .unwrap()
    } else {
        let runtime = SessionRuntime::open(current, backend, Rc::new(AcpPromptHandler))
            .await
            .unwrap();
        runtime.attach_journal(store.clone(), journal_id()).await.unwrap();
        runtime
    };
    {
        let connection = initialized.borrow();
        assert_eq!(connection.provider, route, "fresh provider selection must be admitted");
        assert_eq!(
            connection.configured_model.as_ref().map(ModelId::as_str),
            Some(selected),
            "fresh configured model must be admitted",
        );
        assert_eq!(
            connection.selected_model.as_ref().map(ModelId::as_str),
            Some(selected),
            "fresh selected model must be admitted",
        );
    }
    assert_eq!(model.requests.load(Ordering::SeqCst), 0);
    let observations = Rc::new(Observations::default());
    runtime.observe(observations.clone()).await;
    let (_, task) = runtime.resume_in_fresh_host("resume").await;
    task.expect("actual public recovery task").await;
    let result = runtime.result("resume");
    if accepted {
        assert_eq!(result.disposition, Disposition::Accepted, "{result:?}");
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        let events = observations.0.borrow().clone();
        let answer = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::TextChunk {
                    origin: TextOrigin::Assistant,
                    text,
                } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(answer, "fresh-host-result");
        let outcomes = events
            .iter()
            .filter_map(|event| match event {
                SessionEvent::TurnFinished { outcome } => Some(*outcome),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(outcomes, [trogonai_harness_types::TurnPresentationOutcome::Completed]);
        assert!(!events.iter().any(|event| matches!(event, SessionEvent::Error { .. })));
        let after = runtime.journal_state().await.unwrap();
        assert!(after.open_turn().is_none());
        let Some(HistoryTurn::Assistant(turn)) = after.history().last() else {
            panic!("fresh host must commit a completed assistant turn");
        };
        assert_eq!(turn.assistant, "fresh-host-result");
    } else {
        assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert!(
            result
                .message
                .unwrap()
                .contains("captured provider, model, and credential authority")
        );
        let after = runtime.journal_state().await.unwrap();
        let checkpoint = after.open_turn().unwrap().checkpoint();
        assert_eq!(checkpoint.authority, captured.checkpoint.authority);
        assert_eq!(checkpoint.user, captured.checkpoint.user);
        assert_eq!(checkpoint.execution, captured.checkpoint.execution);
    }
}

#[test]
fn actual_host_binding_is_captured_and_resumes_in_a_fresh_host_and_claim() {
    block_on(async {
        for claimed in [false, true] {
            let captured = capture(Some(admitted_a()), claimed).await;
            assert_eq!(
                captured.checkpoint.authority.credential_source,
                Some(CredentialSource::HostManaged)
            );
            assert_eq!(
                captured.checkpoint.authority.credential_identity,
                Some(CredentialAuthority::derive_host_provider(admitted_a()))
            );
            resume(
                &captured,
                Some(admitted_a()),
                ProviderId::Gateway,
                "offline/r-model",
                true,
            )
            .await;
        }
    });
}

#[test]
fn missing_or_changed_fresh_binding_refuses_before_provider_work() {
    block_on(async {
        for claimed in [false, true] {
            for current in [None, Some(admitted_b())] {
                let captured = capture(Some(admitted_a()), claimed).await;
                resume(&captured, current, ProviderId::Gateway, "offline/r-model", false).await;
            }
        }
    });
}

#[test]
fn an_unbound_old_capture_is_not_blessed_by_a_fresh_bound_host() {
    block_on(async {
        for claimed in [false, true] {
            let captured = capture(None, claimed).await;
            assert_eq!(captured.checkpoint.authority.credential_source, None);
            assert_eq!(captured.checkpoint.authority.credential_identity, None);
            resume(
                &captured,
                Some(admitted_a()),
                ProviderId::Gateway,
                "offline/r-model",
                false,
            )
            .await;
        }
    });
}

#[test]
fn fresh_route_or_model_mismatch_still_refuses_a_matching_binding() {
    block_on(async {
        let captured = capture(Some(admitted_a()), false).await;
        resume(
            &captured,
            Some(admitted_a()),
            ProviderId::Gateway,
            "offline/model-b",
            false,
        )
        .await;
        let captured = capture(Some(admitted_a()), false).await;
        resume(
            &captured,
            Some(admitted_a()),
            ProviderId::Codex,
            "offline/r-model",
            false,
        )
        .await;
    });
}

#[test]
fn serialization_shape_and_exact_legacy_public_matcher_remain_fail_closed() {
    block_on(async {
        let captured = capture(Some(admitted_a()), false).await;
        let full = trogonai_harness_session::durable_state_codec::recovery_checkpoint_json(&captured.checkpoint);
        assert!(full["version"].as_u64().unwrap() >= 3);
        let decoded = trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&full).unwrap();
        assert_eq!(decoded.authority, captured.checkpoint.authority);
        let encoded = &full["authority"];
        let mut keys = encoded
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(keys, ["credential_identity", "credential_source", "model", "provider"]);
        assert_eq!(encoded["credential_source"], "host_managed_bound_v1");
        assert!(
            parse_turn_authority(encoded).is_err(),
            "unchanged legacy public authority parser refuses the new source discriminator"
        );
        assert!("host_managed_bound_v1".parse::<CredentialSource>().is_err());
        assert!("host_managed".parse::<CredentialSource>().is_err());
        assert_eq!(
            captured
                .checkpoint
                .authority
                .credential_identity
                .unwrap()
                .digest()
                .to_string(),
            "cb2b33c161ec034f11559066fbe4643904d2e8272a46f30945d271f87e6f9c8d",
            "independent fixed vector for the new domain and explicit admitted binding"
        );
        assert!(
            !recovery_credential_authority_matches(&captured.checkpoint, Some(CredentialSource::HostManaged), None),
            "the exact unchanged legacy public matcher must reject the newly bound digest"
        );
        assert_ne!(
            captured.checkpoint.authority.credential_identity,
            CredentialAuthority::derive(CredentialSource::HostManaged, None)
        );
        let current = BoundHostProvider::capture(Model::new(Some(admitted_a()), false)).unwrap();
        assert!(recovery_credential_authority_matches_with_host_provider(
            &captured.checkpoint,
            Some(CredentialSource::HostManaged),
            None,
            Some(&current)
        ));
        let mut old_slot = captured.checkpoint.clone();
        old_slot.authority.credential_identity = CredentialAuthority::derive(CredentialSource::HostManaged, None);
        assert!(!recovery_credential_authority_matches_with_host_provider(
            &old_slot,
            Some(CredentialSource::HostManaged),
            None,
            Some(&current)
        ));
        let mut slot_wire = full.clone();
        slot_wire["authority"]["credential_identity"] =
            serde_json::Value::String(old_slot.authority.credential_identity.unwrap().digest().to_string());
        assert!(trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&slot_wire).is_err());
        let mut raw_host_wire = full.clone();
        raw_host_wire["authority"]["credential_source"] = serde_json::Value::String("host_managed".to_owned());
        assert!(trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&raw_host_wire).is_err());
    });
}

#[test]
fn public_matching_keeps_missing_source_account_and_history_only_refusals() {
    block_on(async {
        let captured = capture(Some(admitted_a()), false).await;
        let current = BoundHostProvider::capture(Model::new(Some(admitted_a()), false)).unwrap();
        let checkpoint = &captured.checkpoint;
        for source in [
            None,
            Some(CredentialSource::StoredKey),
            Some(CredentialSource::AiGatewayApiKey),
        ] {
            assert!(!recovery_credential_authority_matches_with_host_provider(
                checkpoint,
                source,
                None,
                Some(&current)
            ));
        }
        let account_a = CredentialAccountId::parse("account-a").unwrap();
        let account_b = CredentialAccountId::parse("account-b").unwrap();
        assert!(!recovery_credential_authority_matches_with_host_provider(
            checkpoint,
            Some(CredentialSource::HostManaged),
            Some(&account_a),
            Some(&current)
        ));
        let mut missing = checkpoint.clone();
        missing.authority.credential_source = None;
        assert!(!recovery_credential_authority_matches_with_host_provider(
            &missing,
            Some(CredentialSource::HostManaged),
            None,
            Some(&current)
        ));
        let mut missing = checkpoint.clone();
        missing.authority.credential_identity = None;
        assert!(!recovery_credential_authority_matches_with_host_provider(
            &missing,
            Some(CredentialSource::HostManaged),
            None,
            Some(&current)
        ));
        let mut history = checkpoint.clone();
        history.disposition = RecoveryCheckpointDisposition::HistoryOnly;
        assert!(should_reject_recovery_authority_with_host_provider(
            &history,
            Some(CredentialSource::HostManaged),
            None,
            Some(&current)
        ));
        let mut subscription = checkpoint.clone();
        subscription.authority.credential_source = Some(CredentialSource::ChatgptSubscription);
        subscription.authority.credential_identity =
            CredentialAuthority::derive(CredentialSource::ChatgptSubscription, Some(&account_a));
        assert!(recovery_credential_authority_matches_with_host_provider(
            &subscription,
            Some(CredentialSource::ChatgptSubscription),
            Some(&account_a),
            None
        ));
        assert!(!recovery_credential_authority_matches_with_host_provider(
            &subscription,
            Some(CredentialSource::ChatgptSubscription),
            None,
            None
        ));
        assert!(!recovery_credential_authority_matches_with_host_provider(
            &subscription,
            Some(CredentialSource::ChatgptSubscription),
            Some(&account_b),
            None
        ));
    });
}

#[test]
fn claimed_actual_host_binding_is_captured_and_finishes_in_a_fresh_claim() {
    block_on(async {
        let captured = capture(Some(admitted_a()), true).await;
        resume(
            &captured,
            Some(admitted_a()),
            ProviderId::Gateway,
            "offline/r-model",
            true,
        )
        .await;
    });
}

#[test]
fn a_bound_provider_with_direct_authorization_refuses_before_model_work() {
    block_on(async {
        let root = Root::new();
        let model = Model::new(Some(admitted_a()), false);
        let current = state_with_credential(
            model.clone(),
            ProviderId::Gateway,
            "offline/r-model",
            Some("fixture-only-direct-authorization"),
        );
        let runtime = SessionRuntime::open(
            current,
            Rc::new(WasmSessionBackend::new(Sessions::default())),
            Rc::new(AcpPromptHandler),
        )
        .await
        .unwrap();
        runtime.attach_journal(root.store(), journal_id()).await.unwrap();
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        let (_, task) = runtime
            .prompt("direct-bound", "Refuse contradictory provider authority.", &[])
            .await;
        task.expect("actual public prompt task").await;
        let result = runtime.result("direct-bound");
        assert_eq!(
            model.requests.load(Ordering::SeqCst),
            0,
            "bound host identity cannot admit directly authorized work: {result:?}"
        );
        assert_eq!(result.disposition, Disposition::Rejected, "{result:?}");
        assert!(runtime.journal_state().await.unwrap().open_turn().is_none());
    });
}

#[test]
fn explicit_fixture_routes_and_models_are_admitted_without_provider_work() {
    block_on(async {
        for route in [ProviderId::Gateway, ProviderId::Codex] {
            for selected in ["offline/r-model", "offline/model-b"] {
                let model = Model::new(Some(admitted_a()), false);
                let current = state(model.clone(), route, selected);
                let initialized = Rc::clone(&current.connection);
                let runtime = SessionRuntime::open(
                    current,
                    Rc::new(WasmSessionBackend::new(Sessions::default())),
                    Rc::new(AcpPromptHandler),
                )
                .await
                .unwrap();
                {
                    let connection = initialized.borrow();
                    assert_eq!(connection.provider, route);
                    assert_eq!(
                        connection.configured_model.as_ref().map(ModelId::as_str),
                        Some(selected)
                    );
                    assert_eq!(connection.selected_model.as_ref().map(ModelId::as_str), Some(selected));
                }
                assert_eq!(model.requests.load(Ordering::SeqCst), 0);
                drop(runtime);
            }
        }
    });
}

#[path = "host_provider_authority/distinct_journal_images_tests.rs"]
mod distinct_journal_images_tests;
#[path = "host_provider_authority/recorded_read_readmission_tests.rs"]
mod recorded_read_readmission_tests;
