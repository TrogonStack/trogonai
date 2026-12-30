use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::Credential;
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::*;
use crate::fixture::{self, Collected};
use crate::jsonrpc::RequestId;
use crate::jsonrpc::SessionStoreFailure;
use crate::sessions::SessionSpeedSelection;
use serde_json::json;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_contracts::PermissionMode::{Ask, Auto, Yolo};
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState};
use trogonai_harness_session::turn_authority::TurnAuthority;
use trogonai_harness_tooling::{Mode, Modes, ReadOnlyTools};
use trogonai_harness_types::service_tier::{PremiumLatencyCapability, ServiceTierPreference, ServiceTierSelection};
use trogonai_harness_types::{ExecutionMemory, ModelRecoveryAction, ModelRecoveryCause, ProviderId, UserTurn};

/// A store held in memory, stamping each write with a counter.
///
/// Its fields are `Rc`-wrapped so a clone shares the same records rather
/// than starting a second, empty store: [`WasmSessionBackend::clone`] is
/// how a session's [`HistoryTurnCommitter`] handle reaches this store, and
/// a deep-cloning double would make that handle write somewhere the test
/// never reads back from.
#[derive(Default, Clone)]
pub(crate) struct MemoryStore {
    records: Rc<RefCell<BTreeMap<String, StoredSession>>>,
    writes: Rc<Cell<u64>>,
    refusing: Rc<Cell<bool>>,
}

impl MemoryStore {
    fn refuse(&self) {
        self.refusing.set(true);
    }

    fn stored(&self, id: &str) -> Option<StoredSession> {
        self.records.borrow().get(id).cloned()
    }
}

#[async_trait(?Send)]
impl WasmSessionStore for MemoryStore {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        if self.refusing.get() {
            return Err(StoreError::Unavailable);
        }
        Ok(self.stored(id.as_str()))
    }

    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        if self.refusing.get() {
            return Err(StoreError::Unavailable);
        }
        let mut records = self.records.borrow_mut();
        let current = records.get(state.id.as_str()).map(|held| held.revision.as_str());
        if current != expected {
            return Err(StoreError::RevisionConflict);
        }
        self.writes.set(self.writes.get() + 1);
        let revision = self.writes.get().to_string();
        records.insert(
            state.id.as_str().to_owned(),
            StoredSession {
                state: state.clone(),
                revision: revision.clone(),
            },
        );
        Ok(revision)
    }

    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        if self.refusing.get() {
            return Err(StoreError::Unavailable);
        }
        Ok(self
            .records
            .borrow()
            .values()
            .map(|held| SessionEntry {
                id: held.state.id.clone(),
                updated_at: held.state.updated_at,
            })
            .collect())
    }

    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        if self.refusing.get() {
            return Err(StoreError::Unavailable);
        }
        self.records.borrow_mut().remove(id.as_str());
        Ok(())
    }
}

fn writer_checkpoint() -> trogonai_harness_session::durable_state::RecoveryCheckpoint {
    trogonai_harness_session::durable_state::RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(4).expect("a turn"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

struct ForwardStore<'a> {
    inner: &'a MemoryStore,
    failure: Option<StoreError>,
    uncertain: bool,
    calls: Cell<usize>,
}
#[async_trait(?Send)]
impl WasmSessionStore for ForwardStore<'_> {
    async fn load(&self, id: &SessionId) -> Result<Option<StoredSession>, StoreError> {
        self.inner.load(id).await
    }
    async fn list(&self) -> Result<Vec<SessionEntry>, StoreError> {
        self.inner.list().await
    }
    async fn remove(&self, id: &SessionId) -> Result<(), StoreError> {
        self.inner.remove(id).await
    }
    async fn commit(&self, state: &DurableSessionState, expected: Option<&str>) -> Result<String, StoreError> {
        self.calls.set(self.calls.get() + 1);
        if self.uncertain {
            self.inner.commit(state, expected).await?;
        }
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        self.inner.commit(state, expected).await
    }
}

#[test]
fn a_plain_wasm_store_does_not_enable_transcript_adoption() {
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = SessionId::new("session").unwrap();
    assert!(backend.adopted_transcripts(&id).is_none());
}

#[test]
fn portable_checkpoints_are_canonical_before_reopen_and_clear_with_the_committed_turn() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let checkpoint = writer_checkpoint();
    block_on(async {
        let _write = active.log.lock().await;
        active
            .history_turn_committer
            .commit_recovery_checkpoint(&active, &state.host, Some(checkpoint.clone()))
            .await
    })
    .unwrap();
    assert_eq!(
        backend.store().stored(&id).unwrap().state.recovery_checkpoint,
        Some(checkpoint.clone())
    );
    let loaded = Collected::default();
    let mut reopened = initialized_state(loaded.clone());
    block_on(backend.load_session(&mut reopened, &request(2, "session/load", json!({"sessionId":id})))).unwrap();
    let reopened = reopened.active_session.unwrap();
    assert_eq!(
        reopened.wasm.borrow().as_ref().unwrap().state.recovery_checkpoint,
        Some(checkpoint.clone())
    );
    assert!(reopened.runtime.borrow().history().is_empty());

    let turn = HistoryTurn::from(AssistantHistoryTurn::new(checkpoint.user, "done"));
    active.runtime.borrow_mut().append_history_entry(turn.clone());
    block_on(async {
        let _write = active.log.lock().await;
        active
            .history_turn_committer
            .commit_history_turn(&active, &state.host, &turn)
            .await
    })
    .unwrap();
    let stored = backend.store().stored(&id).unwrap();
    assert!(stored.state.recovery_checkpoint.is_none());
    assert_eq!(stored.state.history.turns(), &[turn]);
}

#[test]
fn portable_checkpoint_failures_never_adopt_an_unacknowledged_revision() {
    for (failure, uncertain) in [
        (StoreError::RevisionConflict, false),
        (StoreError::Unavailable, false),
        (StoreError::Unavailable, true),
    ] {
        let sink = Collected::default();
        let mut state = initialized_state(sink.clone());
        let canonical = WasmSessionBackend::new(MemoryStore::default());
        let id = new_session(&canonical, &mut state, &sink);
        let active = state.active_session.clone().unwrap();
        let previous = active.wasm.borrow().clone();
        let backend = WasmSessionBackend::new(ForwardStore {
            inner: canonical.store(),
            failure: Some(failure),
            uncertain,
            calls: Cell::new(0),
        });
        let checkpoint = writer_checkpoint();
        assert!(
            block_on(async {
                let _write = active.log.lock().await;
                backend
                    .commit_recovery_checkpoint(&active, &state.host, Some(checkpoint.clone()))
                    .await
            })
            .is_err()
        );
        let current = active.wasm.borrow().clone().unwrap();
        let previous = previous.unwrap();
        assert_eq!(current.state, previous.state);
        assert_eq!(current.revision, previous.revision);
        assert_eq!(
            canonical.store().stored(&id).unwrap().state.recovery_checkpoint,
            uncertain.then_some(checkpoint)
        );
    }
}

#[test]
fn identical_checkpoint_barriers_still_refuse_a_lost_canonical_revision() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let checkpoint = writer_checkpoint();
    block_on(async {
        let _write = active.log.lock().await;
        backend
            .commit_recovery_checkpoint(&active, &state.host, Some(checkpoint.clone()))
            .await
    })
    .unwrap();
    let held = active.wasm.borrow().clone();
    let mut external = backend.store().stored(&id).unwrap();
    external.state.updated_at = UnixMillis::new(external.state.updated_at.as_millis() + 1);
    block_on(backend.store().commit(&external.state, Some(&external.revision))).unwrap();
    let replacement = backend.store().stored(&id).unwrap();
    let outcome = block_on(async {
        let _write = active.log.lock().await;
        backend
            .commit_recovery_checkpoint(&active, &state.host, Some(checkpoint))
            .await
    });
    assert!(outcome.is_err());
    let current = active.wasm.borrow().clone().unwrap();
    let held = held.unwrap();
    assert_eq!(current.state, held.state);
    assert_eq!(current.revision, held.revision);
    assert_eq!(backend.store().stored(&id).unwrap(), replacement);
}

#[test]
fn forwarding_turn_writer_acknowledges_only_success_and_stops_after_conflict_or_uncertain_commit() {
    for (failure, uncertain) in [
        (None, false),
        (Some(StoreError::RevisionConflict), false),
        (Some(StoreError::Unavailable), true),
    ] {
        let sink = Collected::default();
        let mut state = initialized_state(sink.clone());
        let backend = WasmSessionBackend::new(MemoryStore::default());
        let id = new_session(&backend, &mut state, &sink);
        let active = state.active_session.clone().unwrap();
        let mut session = active.wasm.borrow().clone().unwrap();
        session.state.recovery_checkpoint = Some(writer_checkpoint());
        session.state.permission_state =
            trogonai_harness_permissions::SessionPermissions::from_rules(std::num::NonZeroU64::new(7).unwrap(), vec![])
                .unwrap();
        let before = session.clone();
        let store = ForwardStore {
            inner: backend.store(),
            failure: failure.clone(),
            uncertain,
            calls: Cell::new(0),
        };
        let mut writer = WasmTurnWriter::new(&mut session, &store);
        let receipt = trogonai_harness_session::reply_usage::ReplyUsage {
            id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([74; 16]),
            usage: ProviderUsage {
                input_tokens: Some(9),
                ..Default::default()
            },
        };
        let tracer = &state.host.tracer;
        let result = block_on(writer.append_event(SessionUpdate::ReplyUsageRecorded(receipt.clone()), 5, tracer));
        if failure.is_none() {
            result.unwrap();
            assert_ne!(writer.session.revision, before.revision);
            let revision = writer.session.revision.clone();
            block_on(writer.append_event(SessionUpdate::ReplyUsageRecorded(receipt.clone()), 6, tracer)).unwrap();
            assert_eq!(writer.session.revision, revision);
            assert_eq!(store.calls.get(), 1);
            assert_eq!(writer.state().reply_usage.total(), receipt.usage);
            assert_eq!(writer.state().permission_state, before.state.permission_state);
            assert_eq!(writer.state().recovery_checkpoint, before.state.recovery_checkpoint);
            assert_eq!(backend.store().stored(&id).unwrap().state, *writer.state());
        } else {
            assert!(matches!(
                (&failure, result),
                (Some(StoreError::RevisionConflict), Err(TurnWriteError::Conflict))
                    | (Some(StoreError::Unavailable), Err(TurnWriteError::Unavailable))
            ));
            assert_eq!(writer.state(), &before.state);
            assert_eq!(writer.session.revision, before.revision);
            assert!(block_on(writer.append_event(SessionUpdate::ReplyUsageRecorded(receipt), 6, tracer)).is_err());
            assert_eq!(store.calls.get(), 1);
            assert_eq!(
                backend.store().stored(&id).unwrap().state.reply_usage.is_empty(),
                !uncertain
            );
        }
    }
}

#[test]
fn turn_writer_preserves_recovery_permissions_and_context_across_cas_commits() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let mut session = active.wasm.borrow().clone().unwrap();
    session.state.permission_state =
        trogonai_harness_permissions::SessionPermissions::from_rules(std::num::NonZeroU64::new(7).unwrap(), vec![])
            .unwrap();
    let permissions = session.state.permission_state.clone();
    let store = ForwardStore {
        inner: backend.store(),
        failure: None,
        uncertain: false,
        calls: Cell::new(0),
    };
    let mut writer = WasmTurnWriter::new(&mut session, &store);
    let writer: &mut dyn TurnWriter = &mut writer;
    let tracer = &state.host.tracer;
    let checkpoint = writer_checkpoint();
    block_on(writer.append_event(
        SessionUpdate::RecoveryCheckpointSet(trogonai_harness_session::event_log::RecoveryCheckpointSet {
            checkpoint: checkpoint.clone(),
        }),
        10,
        tracer,
    ))
    .unwrap();
    assert_eq!(writer.state().recovery_checkpoint, Some(checkpoint));
    let turn = AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("question"), "answer");
    block_on(writer.append_event(
        SessionUpdate::HistoryTurnCommitted(trogonai_harness_session::event_log::HistoryTurnCommitted {
            conversation_language: writer.state().conversation_language.clone(),
            total_input_tokens: 11,
            total_output_tokens: 4,
            work_id: None,
            turn: turn.into(),
        }),
        11,
        tracer,
    ))
    .unwrap();
    assert!(writer.state().recovery_checkpoint.is_none());
    assert_eq!(writer.state().total_input_tokens, 11);
    block_on(writer.commit_context_compaction(
        CompactedSummaryHistoryTurn::new("summary", 1, 1),
        None,
        Some(ContextHistoryCut {
            turns: 1,
            tool_steps: 0,
            steering: 0,
            external_observations: 0,
        }),
        12,
        tracer,
    ))
    .unwrap();
    assert_eq!(writer.state().history.turns().len(), 2);
    assert_eq!(writer.state().history.context_start(), 1);
    assert_eq!(writer.state().history.context().len(), 1);
    assert_eq!(writer.state().permission_state, permissions);
    assert_eq!(backend.store().stored(&id).unwrap().state, *writer.state());
    assert_eq!(store.calls.get(), 3);
}

pub(crate) fn initialized_state(sink: Collected) -> ServerState<OfflineTransport> {
    let state = ServerState::new(fixture::launch_config(), Box::new(sink), fixture::server_host());
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    state
}

fn request(id: i64, method: &str, params: Value) -> Message {
    Message {
        id: Some(RequestId::Integer(id)),
        method: method.to_owned(),
        params: Some(params),
        result: None,
        error: None,
    }
}

fn frame(sink: &Collected, index: usize) -> Value {
    let frames = sink.frames();
    serde_json::from_str(&frames[index]).expect("a JSON frame")
}

fn response_with_id(sink: &Collected, id: i64) -> Value {
    sink.frames()
        .iter()
        .map(|frame| serde_json::from_str::<Value>(frame).expect("a JSON frame"))
        .find(|frame| frame.get("id").and_then(Value::as_i64) == Some(id))
        .expect("a response to the request")
}

fn commit_model<'a>(
    backend: &'a WasmSessionBackend<MemoryStore>,
    session: &'a ActiveSessionState,
    host: &'a ServerHost,
    model: &'a ModelId,
) -> impl std::future::Future<Output = Result<(), ModelCommitError>> + 'a {
    <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::commit_model(
        backend,
        session,
        host,
        model,
        crate::sessions::SessionSpeedSelection::current(&session.settings()),
    )
}

fn commit_effort<'a>(
    backend: &'a WasmSessionBackend<MemoryStore>,
    session: &'a ActiveSessionState,
    host: &'a ServerHost,
    effort: ReasoningEffort,
) -> impl std::future::Future<Output = Result<(), ModelCommitError>> + 'a {
    <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::commit_effort(backend, session, host, effort)
}

fn new_session(
    backend: &WasmSessionBackend<MemoryStore>,
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
) -> String {
    block_on(backend.new_session(state, &request(1, "session/new", json!({})))).expect("the answer reaches the sink");
    response_with_id(sink, 1)["result"]["sessionId"]
        .as_str()
        .expect("a session id")
        .to_owned()
}

struct ConfigInput(std::io::Cursor<Vec<u8>>);

impl crate::jsonrpc::ByteSource for ConfigInput {
    fn read(&mut self, destination: &mut [u8]) -> usize {
        std::io::Read::read(&mut self.0, destination).unwrap()
    }
}

fn serve_config(
    state: &mut ServerState<OfflineTransport>,
    backend: &WasmSessionBackend<MemoryStore>,
    id: i64,
    config_id: &str,
    value: &str,
) {
    let session_id = state.active_session.as_ref().unwrap().session_id.clone();
    let frame = json!({"jsonrpc":"2.0", "id":id, "method":"session/set_config_option",
            "params":{"sessionId":session_id.as_str(), "configId":config_id, "value":value}});
    let input = ConfigInput(std::io::Cursor::new(format!("{frame}\n").into_bytes()));
    block_on(state.serve(
        crate::jsonrpc::Reader::new(input),
        Rc::new(backend.clone()),
        Rc::new(crate::prompt_seam::NoPromptHandler),
    ));
}

fn speed_catalog(state: &ServerState<OfflineTransport>) {
    let entries = trogonai_harness_gateway::catalog_json::parse_catalog(
        r#"{"data":[{"id":"gpt-4","pricing":{"fast":{}}}, {"id":"plain"}]}"#,
        trogonai_harness_gateway::CatalogView::Full,
    )
    .unwrap();
    state.connection.borrow_mut().capability_resolver.adopt(
        entries,
        trogonai_harness_types::ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
}

fn fast_value(response: &Value) -> Option<&str> {
    response["result"]["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == "fast")?["currentValue"]
        .as_str()
}

struct PremiumHost {
    support: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl trogonai_harness_contracts::provider::StreamProvider for PremiumHost {
    async fn stream(
        &self,
        _: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<trogonai_harness_contracts::provider::EventStream, trogonai_harness_contracts::provider::ProviderError>
    {
        panic!("configuration must not deliver a model request")
    }

    async fn models(&self) -> Result<Vec<ModelId>, trogonai_harness_contracts::provider::ProviderError> {
        Ok(Vec::new())
    }

    async fn premium_latency_capability(
        &self,
        model: &ModelId,
        _: &trogonai_harness_types::ProviderRouting,
    ) -> Result<
        trogonai_harness_types::service_tier::PremiumLatencyCapability,
        trogonai_harness_contracts::provider::ProviderError,
    > {
        Ok(
            if self.support.load(std::sync::atomic::Ordering::SeqCst) && model.as_str() == "openai/gpt-6-astra" {
                PremiumLatencyCapability::Ultrafast
            } else {
                PremiumLatencyCapability::Unsupported
            },
        )
    }
}

fn premium_state(
    sink: Collected,
    supported: bool,
) -> (ServerState<OfflineTransport>, Arc<std::sync::atomic::AtomicBool>) {
    let support = Arc::new(std::sync::atomic::AtomicBool::new(supported));
    let mut state = initialized_state(sink);
    Rc::get_mut(&mut state.cfg).unwrap().stream_provider = Some(Arc::new(PremiumHost {
        support: support.clone(),
    }));
    let model = ModelId::new("openai/gpt-6-astra").unwrap();
    state.connection.borrow_mut().configured_model = Some(model.clone());
    state.connection.borrow_mut().selected_model = Some(model);
    let entries = trogonai_harness_gateway::catalog_json::parse_catalog(
            r#"{"data":[{"id":"openai/gpt-6-astra","owned_by":"OpenAI","pricing":{"fast":{},"service_tiers":{"ultrafast":{"input":"1","output":"1"}}}}, {"id":"plain"}]}"#,
            trogonai_harness_gateway::CatalogView::Full,
        ).unwrap();
    state.connection.borrow_mut().capability_resolver.adopt(
        entries,
        trogonai_harness_types::ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
    (state, support)
}

fn premium_value(response: &Value) -> Option<&str> {
    response["result"]["configOptions"]
        .as_array()?
        .iter()
        .find(|option| option["id"] == "ultrafast")?["currentValue"]
        .as_str()
}

#[test]
fn premium_controls_require_host_support_and_reject_invalid_values_without_mutation() {
    let sink = Collected::default();
    let (mut state, _) = premium_state(sink.clone(), false);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    assert_eq!(premium_value(&response_with_id(&sink, 1)), None);
    for (request, value) in [(2, "true"), (3, "yes")] {
        serve_config(&mut state, &backend, request, "ultrafast", value);
        assert!(response_with_id(&sink, request).get("error").is_some());
        assert_eq!(backend.store().stored(&id).unwrap().revision, "1");
        assert!(
            !state
                .active_session
                .as_ref()
                .unwrap()
                .settings()
                .service_tier
                .effective()
                .enabled()
        );
    }
    serve_config(&mut state, &backend, 4, "ultrafast", "false");
    assert!(response_with_id(&sink, 4).get("result").is_some());
}

#[test]
fn premium_selection_is_exclusive_durable_and_failure_keeps_both_preferences() {
    let sink = Collected::default();
    let (mut state, _) = premium_state(sink.clone(), true);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    assert_eq!(premium_value(&response_with_id(&sink, 1)), Some("false"));
    serve_config(&mut state, &backend, 2, "fast", "true");
    backend.store().refuse();
    serve_config(&mut state, &backend, 3, "ultrafast", "true");
    assert!(response_with_id(&sink, 3).get("error").is_some());
    assert!(state.active_session.as_ref().unwrap().settings().fast_mode);
    assert_eq!(backend.store().stored(&id).unwrap().revision, "2");
    backend.store().refusing.set(false);
    serve_config(&mut state, &backend, 4, "ultrafast", "true");
    assert_eq!(premium_value(&response_with_id(&sink, 4)), Some("true"));
    assert!(!state.active_session.as_ref().unwrap().settings().fast_mode);
    assert_eq!(
        backend.store().stored(&id).unwrap().state.preferences.service_tier,
        ServiceTierPreference::Ultrafast
    );
    block_on(backend.load_session(&mut state, &request(5, "session/load", json!({"sessionId":id})))).unwrap();
    assert_eq!(premium_value(&response_with_id(&sink, 5)), Some("true"));
    serve_config(&mut state, &backend, 6, "ultrafast", "false");
    block_on(backend.load_session(&mut state, &request(7, "session/load", json!({"sessionId":id})))).unwrap();
    assert_eq!(premium_value(&response_with_id(&sink, 7)), Some("false"));
    serve_config(&mut state, &backend, 8, "ultrafast", "true");
    serve_config(&mut state, &backend, 9, "fast", "true");
    assert_eq!(premium_value(&response_with_id(&sink, 9)), Some("false"));
    assert!(state.active_session.as_ref().unwrap().settings().fast_mode);
}

#[test]
fn a_model_change_clears_host_premium_choices_without_latent_reactivation() {
    let sink = Collected::default();
    let (mut state, _) = premium_state(sink.clone(), true);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    serve_config(&mut state, &backend, 2, "ultrafast", "true");
    state.connection.borrow_mut().service_tier.process_override =
        Some(trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast);
    state
        .active_session
        .as_ref()
        .unwrap()
        .settings_mut()
        .service_tier
        .process_override = Some(trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast);
    serve_config(&mut state, &backend, 3, "model", "plain");
    assert_eq!(premium_value(&response_with_id(&sink, 3)), None);
    assert!(
        !backend
            .store()
            .stored(&id)
            .unwrap()
            .state
            .preferences
            .service_tier
            .enabled()
    );
    serve_config(&mut state, &backend, 4, "model", "openai/gpt-6-astra");
    assert_eq!(premium_value(&response_with_id(&sink, 4)), Some("false"));
    block_on(backend.load_session(&mut state, &request(5, "session/load", json!({"sessionId":id})))).unwrap();
    assert_eq!(premium_value(&response_with_id(&sink, 5)), Some("false"));
}

#[test]
fn revoked_premium_support_clears_durable_and_process_choices_without_reactivation() {
    let sink = Collected::default();
    let (mut state, support) = premium_state(sink.clone(), true);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    serve_config(&mut state, &backend, 2, "ultrafast", "true");
    assert_eq!(premium_value(&response_with_id(&sink, 2)), Some("true"));
    support.store(false, std::sync::atomic::Ordering::SeqCst);
    state.connection.borrow_mut().service_tier.process_override =
        Some(trogonai_harness_types::service_tier::ServiceTierPreference::Ultrafast);
    block_on(backend.load_session(&mut state, &request(3, "session/load", json!({"sessionId":id})))).unwrap();
    assert_eq!(premium_value(&response_with_id(&sink, 3)), None);
    assert!(
        !backend
            .store()
            .stored(&id)
            .unwrap()
            .state
            .preferences
            .service_tier
            .enabled()
    );
    assert!(
        !state
            .active_session
            .as_ref()
            .unwrap()
            .settings()
            .service_tier
            .effective()
            .enabled()
    );
    support.store(true, std::sync::atomic::Ordering::SeqCst);
    block_on(backend.load_session(&mut state, &request(4, "session/load", json!({"sessionId":id})))).unwrap();
    assert_eq!(premium_value(&response_with_id(&sink, 4)), Some("false"));
}

#[test]
fn fast_is_advertised_persisted_and_restored_in_new_and_load_replies() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    assert_eq!(fast_value(&response_with_id(&sink, 1)), Some("false"));
    serve_config(&mut state, &backend, 2, "fast", "true");
    assert_eq!(fast_value(&response_with_id(&sink, 2)), Some("true"));
    assert!(backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
    for id in [3, 4] {
        let msg = request(id, "session/load", json!({"sessionId":session_id}));
        block_on(backend.load_session(&mut state, &msg)).unwrap();
        assert_eq!(fast_value(&response_with_id(&sink, id)), Some("true"));
    }
    serve_config(&mut state, &backend, 5, "fast", "false");
    block_on(backend.load_session(&mut state, &request(6, "session/load", json!({"sessionId":session_id})))).unwrap();
    assert_eq!(fast_value(&response_with_id(&sink, 6)), Some("false"));
    assert!(!backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
}

#[test]
fn a_model_switch_clears_fast_durably_without_latent_reactivation() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    serve_config(&mut state, &backend, 2, "fast", "true");
    serve_config(&mut state, &backend, 3, "model", "plain");
    assert_eq!(fast_value(&response_with_id(&sink, 3)), None);
    assert!(!state.active_session.as_ref().unwrap().settings().fast_mode);
    assert!(!backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
    serve_config(&mut state, &backend, 4, "model", "gpt-4");
    assert_eq!(fast_value(&response_with_id(&sink, 4)), Some("false"));
}

#[test]
fn invalid_speed_and_unknown_config_ids_leave_live_and_durable_preferences_unchanged() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    for (id, config_id, value) in [(2, "fast", "on"), (3, "speed", "true")] {
        serve_config(&mut state, &backend, id, config_id, value);
        assert_eq!(response_with_id(&sink, id)["error"]["code"], -32602);
        assert_eq!(backend.store().stored(&session_id).unwrap().revision, "1");
        assert!(!state.active_session.as_ref().unwrap().settings().fast_mode);
    }
    serve_config(&mut state, &backend, 4, "model", "plain");
    let revision = backend.store().stored(&session_id).unwrap().revision;
    serve_config(&mut state, &backend, 5, "fast", "true");
    assert_eq!(response_with_id(&sink, 5)["error"]["data"]["capability"], "fast");
    assert_eq!(backend.store().stored(&session_id).unwrap().revision, revision);
    serve_config(&mut state, &backend, 6, "fast", "false");
    assert!(response_with_id(&sink, 6).get("error").is_none());
}

#[test]
fn a_failed_speed_or_model_write_keeps_the_previous_speed_and_revision() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    serve_config(&mut state, &backend, 2, "fast", "true");
    backend.store().refuse();
    for (id, config_id, value) in [(3, "fast", "false"), (4, "model", "plain")] {
        serve_config(&mut state, &backend, id, config_id, value);
        assert_eq!(response_with_id(&sink, id)["error"]["code"], -32603);
        let settings = state.active_session.as_ref().unwrap().settings();
        assert!(settings.fast_mode);
        assert_eq!(settings.model.as_str(), "gpt-4");
        assert_eq!(backend.store().stored(&session_id).unwrap().revision, "2");
    }
}

#[test]
fn opening_a_session_clears_unconfirmed_fast_and_never_reactivates_it() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    state.connection.borrow_mut().fast_mode = true;
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    assert_eq!(fast_value(&response_with_id(&sink, 1)), None);
    assert!(!backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
    speed_catalog(&state);
    block_on(backend.load_session(&mut state, &request(2, "session/load", json!({"sessionId":session_id})))).unwrap();
    assert_eq!(fast_value(&response_with_id(&sink, 2)), Some("false"));
    serve_config(&mut state, &backend, 3, "fast", "true");
    state.connection.borrow_mut().capability_resolver.adopt(
        trogonai_harness_gateway::catalog_json::parse_catalog(
            r#"{"data":[{"id":"gpt-4"}]}"#,
            trogonai_harness_gateway::CatalogView::Full,
        )
        .unwrap(),
        trogonai_harness_types::ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(trogonai_harness_auth::CatalogPublicOnly::NoCredential),
        state.host.clock.as_ref(),
    );
    block_on(backend.load_session(&mut state, &request(4, "session/load", json!({"sessionId":session_id})))).unwrap();
    assert_eq!(fast_value(&response_with_id(&sink, 4)), None);
    assert!(!backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
}

#[test]
fn selecting_fast_clears_both_durable_and_temporary_premium_preferences() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    state.active_session.as_ref().unwrap().settings_mut().service_tier = ServiceTierSelection {
        persisted: ServiceTierPreference::Ultrafast,
        process_override: Some(ServiceTierPreference::Ultrafast),
    };
    serve_config(&mut state, &backend, 2, "fast", "true");
    let settings = state.active_session.as_ref().unwrap().settings();
    assert!(settings.fast_mode);
    assert_eq!(settings.service_tier, ServiceTierSelection::default());
    assert_eq!(
        backend
            .store()
            .stored(&session_id)
            .unwrap()
            .state
            .preferences
            .service_tier,
        ServiceTierPreference::Off
    );
}

#[test]
fn provider_selection_commits_supported_speed_or_rolls_back_the_whole_selection() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    speed_catalog(&state);
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    serve_config(&mut state, &backend, 2, "fast", "true");
    let active = state.active_session.as_ref().unwrap();
    let model = ModelId::new("plain").unwrap();
    let speed = SessionSpeedSelection::current(&active.settings()).supported(
        &trogonai_harness_gateway::capabilities::Capabilities::for_model(model.as_str()),
        trogonai_harness_types::ProviderId::Grok,
    );
    backend.store().refuse();
    let refused = block_on(
        <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::commit_provider(
            &backend,
            active,
            &state.host,
            trogonai_harness_types::ProviderId::Grok,
            &model,
            speed,
        ),
    );
    assert!(refused.is_err());
    assert_eq!(active.settings().provider, trogonai_harness_types::ProviderId::Gateway);
    assert!(active.settings().fast_mode);
    assert_eq!(backend.store().stored(&session_id).unwrap().revision, "2");
    backend.store().refusing.set(false);
    block_on(
        <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::commit_provider(
            &backend,
            active,
            &state.host,
            trogonai_harness_types::ProviderId::Grok,
            &model,
            speed,
        ),
    )
    .unwrap();
    assert_eq!(active.settings().provider, trogonai_harness_types::ProviderId::Grok);
    assert!(!active.settings().fast_mode);
    assert!(!backend.store().stored(&session_id).unwrap().state.preferences.fast_mode);
}

#[test]
fn a_new_session_is_committed_to_the_store_and_answered_with_its_id() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());

    let session_id = new_session(&backend, &mut state, &sink);

    let response = response_with_id(&sink, 1);
    assert_eq!(response["result"]["modes"]["currentModeId"], "inspect");
    assert_eq!(response["result"]["configOptions"][0]["id"], "model");
    assert_eq!(frame(&sink, 1)["method"], "session/update");
    let stored = backend.store().stored(&session_id).expect("the session was stored");
    assert_eq!(stored.revision, "1");
    assert_eq!(stored.state.preferences.model.as_str(), "gpt-4");
    let active = state.active_session.as_ref().expect("the session is active");
    assert_eq!(active.session_id.as_str(), session_id);
    assert_eq!(
        active.wasm.borrow().as_ref().and_then(|wasm| wasm.revision.clone()),
        Some("1".to_owned())
    );
}

#[test]
fn wasm_new_and_load_select_the_startup_policy_and_reset_local_changes() {
    for permission in [Ask, Auto, Yolo] {
        let registry = Modes::new(
            trogonai_harness_types::ModeId::new("automatic").unwrap(),
            ReadOnlyTools::none(),
            [
                Mode::new(trogonai_harness_types::ModeId::new("confirm").unwrap(), "Confirm").confirming(Ask),
                Mode::new(trogonai_harness_types::ModeId::new("automatic").unwrap(), "Automatic").confirming(Auto),
                Mode::new(
                    trogonai_harness_types::ModeId::new("unrestricted").unwrap(),
                    "Unrestricted",
                )
                .confirming(Yolo),
            ],
        );
        let expected = match permission {
            Ask => "confirm",
            Auto => "automatic",
            Yolo => "unrestricted",
        };
        let sink = Collected::default();
        let backend = WasmSessionBackend::new(MemoryStore::default());
        let mut state = initialized_state(sink.clone());
        Rc::get_mut(&mut state.cfg).unwrap().mode_registry = registry.clone();
        state.connection.borrow_mut().permission_mode = permission;
        let session_id = new_session(&backend, &mut state, &sink);
        for id in [1, 2, 3] {
            if id == 3 {
                block_on(state.release_active_session());
                state = initialized_state(sink.clone());
                Rc::get_mut(&mut state.cfg).unwrap().mode_registry = registry.clone();
                state.connection.borrow_mut().permission_mode = permission;
            }
            if id != 1 {
                block_on(backend.load_session(
                    &mut state,
                    &request(id, "session/load", json!({"sessionId":session_id})),
                ))
                .unwrap();
            }
            let active = state.active_session.as_ref().unwrap();
            assert_eq!(active.settings().mode.as_str(), expected);
            assert_eq!(active.settings().permission_mode, permission);
            let reply = response_with_id(&sink, id);
            assert_eq!(reply["result"]["modes"]["currentModeId"], expected);
            assert_eq!(
                reply["result"]["configOptions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|option| option["id"] == "mode")
                    .unwrap()["currentValue"],
                expected
            );
            crate::server::apply_session_mode(&registry, active, "unrestricted").unwrap();
            assert_eq!(state.connection.borrow().permission_mode, permission);
        }
    }
}

#[test]
fn an_unrepresented_wasm_startup_policy_leaves_storage_and_the_active_session_untouched() {
    let sink = Collected::default();
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let mut state = initialized_state(sink.clone());
    let session_id = new_session(&backend, &mut state, &sink);
    let writes = backend.store().writes.get();
    let active = state.active_session.as_ref().unwrap().clone();
    let before = active.settings().clone();
    state.connection.borrow_mut().permission_mode = trogonai_harness_contracts::PermissionMode::Yolo;
    for (id, method, target) in [
        (2, "session/new", ""),
        (3, "session/load", session_id.as_str()),
        (4, "session/load", "another"),
    ] {
        let msg = request(id, method, json!({"sessionId":target}));
        if method == "session/new" {
            block_on(backend.new_session(&mut state, &msg))
        } else {
            block_on(backend.load_session(&mut state, &msg))
        }
        .unwrap();
        assert_eq!(
            response_with_id(&sink, id)["error"]["code"],
            crate::jsonrpc::error_code::INVALID_PARAMS
        );
        assert_eq!(state.active_session.as_ref().unwrap().session_id, active.session_id);
        assert_eq!(active.settings().mode, before.mode);
        assert_eq!(active.settings().permission_mode, before.permission_mode);
        assert_eq!(backend.store().writes.get(), writes);
    }
}

#[test]
fn typed_embedding_keeps_the_startup_selection_from_its_backend() {
    struct Captures(Rc<RefCell<Option<crate::prompt_seam::PromptRequest>>>);
    #[async_trait(?Send)]
    impl crate::prompt_seam::PromptHandler<OfflineTransport> for Captures {
        async fn handle_prompt(
            &self,
            _handles: crate::prompt_seam::PromptHandles<OfflineTransport>,
            request: crate::prompt_seam::PromptRequest,
        ) -> Result<crate::prompt_seam::TerminalOutcome, crate::prompt_seam::PromptError> {
            *self.0.borrow_mut() = Some(request);
            Ok(crate::prompt_seam::TerminalOutcome::Response(json!({})))
        }
    }
    for configured in [Some(Yolo), Some(Ask), Some(Auto), None] {
        let mut host = fixture::server_host();
        host.files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/work"));
        let mut environment = trogonai_harness_host::MapEnvironment::new();
        if let Some(permission) = configured {
            environment = environment.with("TROGONAI_AGENT_PERMISSION_MODE", permission.label());
        }
        host.environment = Arc::new(environment);
        let mut cfg = fixture::launch_config()
            .with_home_override("/home/ada".into())
            .with_workspace_root_override("/work".into())
            .with_credential_override("rust-fixture-key");
        cfg.mode_registry = trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tooling::ReadOnlyTools::none());
        let state = ServerState::new(cfg, Box::new(Collected::default()), host);
        let captured = Rc::new(RefCell::new(None));
        let runtime = block_on(crate::embedding::SessionRuntime::open(
            state,
            Rc::new(WasmSessionBackend::new(MemoryStore::default())),
            Rc::new(Captures(captured.clone())),
        ))
        .unwrap();
        let permission = configured.unwrap_or_default();
        let (_, task) = block_on(runtime.prompt("probe", "probe", &[]));
        block_on(task.unwrap());
        let captured = captured.borrow();
        let request = captured.as_ref().unwrap();
        assert_eq!(request.permission_mode, permission);
        assert_eq!(
            request.mode.as_str(),
            match permission {
                Ask => "ask",
                Auto => "auto",
                Yolo => "full-access",
            }
        );
    }
}

#[test]
fn a_store_that_refuses_the_first_write_fails_the_new_session() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    backend.store().refuse();

    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the sink");

    assert_eq!(
        response_with_id(&sink, 1)["error"]["message"],
        "Failed to create session"
    );
    assert!(state.active_session.is_none());
}

#[test]
fn a_new_session_the_store_refuses_says_the_session_store_is_unavailable() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    backend.store().refuse();

    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({}))))
        .expect("the answer reaches the sink");

    let error = &response_with_id(&sink, 1)["error"];
    assert_eq!(error["code"], -32603);
    assert_eq!(error["data"]["code"], "SESSION_STORE_UNAVAILABLE");
    assert_eq!(
        error["data"]["reason"],
        "no session store is available: the host granted none, or it did not answer"
    );
}

#[test]
fn every_store_error_maps_to_the_failure_a_client_can_act_on() {
    for (error, failure) in [
        (StoreError::Unavailable, SessionStoreFailure::Unavailable),
        (StoreError::TooLarge, SessionStoreFailure::TooLarge),
        (StoreError::RevisionConflict, SessionStoreFailure::RevisionConflict),
        (StoreError::InvalidSessionId, SessionStoreFailure::Malformed),
        (StoreError::InvalidUtf8, SessionStoreFailure::Malformed),
        (StoreError::InvalidDurableState, SessionStoreFailure::Malformed),
        (StoreError::InvalidRevision, SessionStoreFailure::Malformed),
        (StoreError::Malformed, SessionStoreFailure::Malformed),
    ] {
        assert_eq!(SessionStoreFailure::from(&error), failure, "{error:?}");
    }
}

#[test]
fn the_session_just_created_is_listed_and_loads_again_on_a_new_connection() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);

    block_on(backend.list_sessions(&mut state, &request(2, "session/list", json!({}))))
        .expect("the answer reaches the sink");
    let listed = response_with_id(&sink, 2);
    assert_eq!(listed["result"]["sessions"][0]["sessionId"], session_id);
    assert_eq!(listed["result"]["sessions"][0]["cwd"], "/work/project");

    let later = Collected::default();
    let mut fresh = initialized_state(later.clone());
    block_on(backend.load_session(
        &mut fresh,
        &request(3, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the sink");

    let loaded = response_with_id(&later, 3);
    assert_eq!(loaded["result"]["configOptions"][0]["currentValue"], "gpt-4");
    assert_eq!(
        fresh
            .active_session
            .as_ref()
            .map(|active| active.session_id.as_str().to_owned()),
        Some(session_id)
    );
}

fn stored_provider(
    backend: &WasmSessionBackend<MemoryStore>,
    session_id: &str,
) -> Option<trogonai_harness_types::ProviderId> {
    backend
        .store()
        .stored(session_id)
        .unwrap()
        .state
        .preferences
        .provider
        .as_deref()
        .copied()
}

fn switch_to_grok(
    backend: &WasmSessionBackend<MemoryStore>,
    state: &ServerState<OfflineTransport>,
) -> Result<(), ModelCommitError> {
    let active = state.active_session.as_ref().unwrap();
    let speed = crate::sessions::SessionSpeedSelection::current(&active.settings());
    block_on(
        <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::commit_provider(
            backend,
            active,
            &state.host,
            trogonai_harness_types::ProviderId::Grok,
            &ModelId::new("grok-model").unwrap(),
            speed,
        ),
    )
}

#[test]
fn a_provider_switch_is_recorded_in_the_store_and_a_refused_one_is_not() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    let started_on = stored_provider(&backend, &session_id);

    backend.store().refuse();
    assert!(switch_to_grok(&backend, &state).is_err());
    assert_eq!(stored_provider(&backend, &session_id), started_on);
    assert_eq!(
        state
            .active_session
            .as_ref()
            .unwrap()
            .wasm
            .borrow()
            .as_ref()
            .unwrap()
            .state
            .preferences
            .provider
            .as_deref()
            .copied(),
        started_on,
        "a refused switch leaves the record it found"
    );

    backend.store().refusing.set(false);
    switch_to_grok(&backend, &state).expect("the switch commits");
    assert_eq!(
        stored_provider(&backend, &session_id),
        Some(trogonai_harness_types::ProviderId::Grok)
    );
}

#[test]
fn a_loaded_session_that_cannot_go_back_runs_on_this_runs_model() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    switch_to_grok(&backend, &state).expect("the switch commits");

    // A new connection with no Grok credential.
    let later = Collected::default();
    let mut fresh = initialized_state(later.clone());
    block_on(backend.load_session(
        &mut fresh,
        &request(3, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the sink");

    let active = fresh.active_session.as_ref().expect("the session loads");
    assert_eq!(active.settings().provider, trogonai_harness_types::ProviderId::Gateway);
    // The model it records names a Grok model; it runs on the model this
    // connection started with instead.
    assert_eq!(active.settings().model.as_str(), "gpt-4");
    let loaded = response_with_id(&later, 3);
    assert_eq!(loaded["result"]["configOptions"][0]["currentValue"], "gpt-4");
}

#[test]
fn an_embedder_that_serves_the_stream_keeps_a_claimed_sessions_model() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    switch_to_grok(&backend, &state).expect("the switch commits");

    // A fresh runtime under an embedder that serves every turn itself.
    let later = Collected::default();
    let mut fresh = initialized_state(later.clone());
    Rc::get_mut(&mut fresh.cfg).unwrap().stream_provider = Some(Arc::new(PremiumHost {
        support: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }));
    block_on(
        <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::open_claimed_session(
            &backend,
            &mut fresh,
            &request(3, "session/claim", json!({})),
            &SessionId::new(session_id.clone()).expect("a session id"),
        ),
    )
    .expect("the answer reaches the sink");

    assert!(
        response_with_id(&later, 3)["result"].is_object(),
        "the claim is answered: {:?}",
        later.frames()
    );
    let active = fresh.active_session.as_ref().expect("the claimed session");
    // The host owns the route and the model. What the session records is
    // what it claimed; nothing here replaces it.
    assert_eq!(active.settings().model.as_str(), "grok-model");
    let stored = backend.store().stored(&session_id).unwrap();
    assert_eq!(stored.state.preferences.model.as_str(), "grok-model");
}

#[test]
fn loading_the_active_session_again_replays_it_without_the_store() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    backend.store().refuse();

    block_on(backend.load_session(
        &mut state,
        &request(2, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the sink");

    assert!(response_with_id(&sink, 2)["result"]["configOptions"].is_array());
}

#[test]
fn a_load_the_store_cannot_answer_says_so() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());

    block_on(backend.load_session(
        &mut state,
        &request(1, "session/load", json!({ "sessionId": "nobody" })),
    ))
    .expect("the answer reaches the sink");
    assert_eq!(response_with_id(&sink, 1)["error"]["message"], "Session not found");

    backend.store().refuse();
    block_on(backend.load_session(
        &mut state,
        &request(2, "session/load", json!({ "sessionId": "nobody" })),
    ))
    .expect("the answer reaches the sink");
    assert_eq!(
        response_with_id(&sink, 2)["error"]["message"],
        "Session could not be loaded"
    );
}

#[test]
fn a_load_or_remove_without_a_session_id_is_refused() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());

    let mut missing_params = request(1, "session/load", Value::Null);
    missing_params.params = None;
    block_on(backend.load_session(&mut state, &missing_params)).expect("the answer reaches the sink");
    block_on(backend.remove_session(&mut state, &request(2, "session/remove", json!({}))))
        .expect("the answer reaches the sink");

    assert_eq!(response_with_id(&sink, 1)["error"]["message"], "Missing params");
    assert_eq!(response_with_id(&sink, 2)["error"]["message"], "Missing sessionId");
}

#[test]
fn removing_the_active_session_forgets_it_and_releases_it() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);

    block_on(backend.remove_session(
        &mut state,
        &request(2, "session/remove", json!({ "sessionId": session_id })),
    ))
    .expect("the answer reaches the sink");

    assert!(response_with_id(&sink, 2)["result"].is_null());
    assert!(backend.store().stored(&session_id).is_none());
    assert!(state.active_session.is_none());
}

#[test]
fn a_remove_the_store_cannot_answer_says_so() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    backend.store().refuse();

    block_on(backend.remove_session(
        &mut state,
        &request(1, "session/remove", json!({ "sessionId": "r-session" })),
    ))
    .expect("the answer reaches the sink");

    assert_eq!(
        response_with_id(&sink, 1)["error"]["message"],
        "Failed to remove session"
    );
}

#[test]
fn a_listing_the_store_cannot_answer_is_empty() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    backend.store().refuse();

    block_on(backend.list_sessions(&mut state, &request(1, "session/list", json!({}))))
        .expect("the answer reaches the sink");

    assert_eq!(response_with_id(&sink, 1)["result"], json!({ "sessions": [] }));
}

#[test]
fn committing_a_model_writes_the_session_back_under_its_next_revision() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().expect("the session is active");
    let model = ModelId::new("gpt-5").expect("valid model id");

    block_on(commit_model(&backend, &active, &state.host, &model)).expect("the model is written");

    assert_eq!(active.settings().model.as_str(), "gpt-5");
    let stored = backend.store().stored(&session_id).expect("the session is stored");
    assert_eq!(stored.revision, "2");
    assert_eq!(stored.state.preferences.model.as_str(), "gpt-5");
    assert_eq!(
        active.wasm.borrow().as_ref().and_then(|wasm| wasm.revision.clone()),
        Some("2".to_owned())
    );
}

#[test]
fn a_model_the_store_will_not_take_is_put_back() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().expect("the session is active");
    backend.store().refuse();
    let model = ModelId::new("gpt-5").expect("valid model id");

    let outcome = block_on(commit_model(&backend, &active, &state.host, &model));

    assert!(matches!(outcome, Err(ModelCommitError::PersistenceUnavailable)));
    assert_eq!(active.settings().model.as_str(), "gpt-4");
}

#[test]
fn a_reloaded_session_counts_its_tokens_from_the_replies_it_persisted() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    for byte in [41, 42] {
        let reply = trogonai_harness_session::reply_usage::ReplyUsage {
            id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([byte; 16]),
            usage: trogonai_harness_types::ProviderUsage {
                input_tokens: Some(700),
                output_tokens: Some(300),
                cache_read_tokens: Some(500),
                ..Default::default()
            },
        };
        block_on(active.persist_reply_usage(&state.host, reply)).unwrap();
    }

    let mut reopened = initialized_state(Collected::default());
    block_on(backend.load_session(&mut reopened, &request(2, "session/load", json!({"sessionId":id})))).unwrap();
    let reopened = reopened.active_session.unwrap();

    assert_eq!(block_on(reopened.tokens_spent()).spent(), 2000);
}

#[test]
fn a_reloaded_session_counts_the_model_calls_its_tools_made_in_an_earlier_process() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    assert_eq!(block_on(active.tokens_spent()).spent(), 0);
    active.count_tool_usage(trogonai_harness_types::ProviderUsage {
        input_tokens: Some(700),
        output_tokens: Some(300),
        ..Default::default()
    });
    assert_eq!(block_on(active.tokens_spent()).spent(), 1000);
    block_on(active.persist_tool_usage(&state.host)).unwrap();

    let mut reopened = initialized_state(Collected::default());
    block_on(backend.load_session(&mut reopened, &request(2, "session/load", json!({"sessionId":id})))).unwrap();
    let reopened = reopened.active_session.unwrap();

    assert_eq!(block_on(reopened.tokens_spent()).spent(), 1000);
}

#[test]
fn reply_receipts_reach_the_portable_store_before_history_and_failed_writes_do_not_acknowledge() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let reply = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([33; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(7),
            cache_read_tokens: Some(0),
            cache_write_tokens: None,
            ..Default::default()
        },
    };
    block_on(active.persist_reply_usage(&state.host, reply.clone())).unwrap();
    block_on(active.persist_reply_usage(&state.host, reply.clone())).unwrap();
    let stored = backend.store().stored(&session_id).unwrap();
    assert_eq!(stored.state.reply_usage.total(), reply.usage);
    assert_eq!(stored.state.reply_usage.receipts().len(), 1);
    assert!(stored.state.history.turns().is_empty());
    let second = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([34; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            cache_write_tokens: Some(0),
            ..Default::default()
        },
    };
    backend.store().refuse();
    assert!(block_on(active.persist_reply_usage(&state.host, second.clone())).is_err());
    assert_eq!(
        active
            .wasm
            .borrow()
            .as_ref()
            .unwrap()
            .state
            .reply_usage
            .receipts()
            .len(),
        1
    );
    backend.store().refusing.set(false);
    block_on(active.persist_reply_usage(&state.host, second)).unwrap();
    assert_eq!(
        backend
            .store()
            .stored(&session_id)
            .unwrap()
            .state
            .reply_usage
            .total()
            .cache_write_tokens,
        Some(0)
    );
}

#[test]
fn committing_effort_writes_the_session_back_under_its_next_revision() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().expect("the session is active");
    let effort = ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("valid effort name"));

    block_on(commit_effort(&backend, &active, &state.host, effort.clone())).expect("the effort is written");

    assert_eq!(active.settings().effort, effort);
    let stored = backend.store().stored(&session_id).expect("the session is stored");
    assert_eq!(stored.revision, "2");
    assert_eq!(stored.state.preferences.effort, effort);
}

#[test]
fn an_effort_the_store_will_not_take_is_put_back() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().expect("the session is active");
    let previous = active.settings().effort.clone();
    backend.store().refuse();
    let effort = ReasoningEffort::Named(trogonai_harness_types::EffortName::new("high").expect("valid effort name"));

    let outcome = block_on(commit_effort(&backend, &active, &state.host, effort));

    assert!(matches!(outcome, Err(ModelCommitError::PersistenceUnavailable)));
    assert_eq!(active.settings().effort, previous);
}

#[test]
fn committing_a_history_turn_writes_the_sessions_current_history_through_the_store() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let session_id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().expect("the session is active");
    *active.kernel_turn_usage.borrow_mut() = ProviderUsage {
        input_tokens: Some(7),
        output_tokens: Some(3),
        ..ProviderUsage::default()
    };
    let turn = HistoryTurn::CompactedSummary(trogonai_harness_types::history::CompactedSummaryHistoryTurn::new(
        "a turn the wasm arm commits through its store",
        1,
        0,
    ));

    block_on(
        active
            .history_turn_committer
            .commit_history_turn(&active, &state.host, &turn),
    )
    .expect("the wasm arm commits through its store");

    let stored = backend.store().stored(&session_id).expect("the session is stored");
    assert_eq!(stored.revision, "2");
    assert_eq!(stored.state.total_input_tokens, 7);
    assert_eq!(stored.state.total_output_tokens, 3);

    let later = Collected::default();
    let mut fresh = initialized_state(later.clone());
    block_on(backend.load_session(
        &mut fresh,
        &request(2, "session/load", json!({ "sessionId": session_id })),
    ))
    .expect("the load answer reaches the sink");
    assert!(
        response_with_id(&later, 2)["result"]["configOptions"].is_array(),
        "history commits must remain loadable"
    );
}

#[test]
fn a_session_without_wasm_state_has_nowhere_to_commit() {
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let host = fixture::server_host();

    let outcome = block_on(commit_wasm_session_locked(
        backend.store(),
        &fixture::active_session(),
        &host,
    ));

    assert_eq!(outcome, Err(WasmCommitError::PersistenceUnavailable));
}

/// Sends `msg` to `backend` the way dispatch does, and the frames it wrote.
fn frames_after(sink: &Collected, before: usize) -> Vec<Value> {
    sink.frames()[before..]
        .iter()
        .map(|frame| serde_json::from_str::<Value>(frame).expect("a JSON frame"))
        .collect()
}

#[test]
fn the_web_core_resumes_a_stored_session_without_replaying_it_and_closes_it() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({})))).expect("a session opens");
    let session_id = state
        .active_session
        .as_ref()
        .expect("a session is open")
        .session_id
        .as_str()
        .to_owned();

    block_on(backend.close_session(
        &mut state,
        &request(2, "session/close", json!({"sessionId": session_id})),
    ))
    .expect("the close is answered");
    assert_eq!(response_with_id(&sink, 2)["result"], json!({}));
    assert!(state.active_session.is_none(), "closing ends the session");

    let before = sink.frames().len();
    block_on(backend.resume_session(
        &mut state,
        &request(3, "session/resume", json!({"sessionId": session_id})),
    ))
    .expect("the resume is answered");
    let frames = frames_after(&sink, before);
    assert!(response_with_id(&sink, 3)["result"].is_object(), "{frames:#?}");
    assert!(
        frames
            .iter()
            .all(|frame| { frame["params"]["update"]["sessionUpdate"] != "user_message_chunk" }),
        "a version 1 resume does not replay what the client already holds: {frames:#?}"
    );
    assert_eq!(
        state
            .active_session
            .as_ref()
            .map(|active| active.session_id.as_str().to_owned()),
        Some(session_id),
        "the stored session is active again"
    );
}

#[test]
fn a_version_two_resume_of_a_web_core_session_ends_its_replay_before_answering() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    state.connection.borrow_mut().protocol_version = crate::wire::ProtocolVersion::V2;
    let backend = WasmSessionBackend::new(MemoryStore::default());
    block_on(backend.new_session(&mut state, &request(1, "session/new", json!({})))).expect("a session opens");
    let session_id = state
        .active_session
        .as_ref()
        .expect("a session is open")
        .session_id
        .as_str()
        .to_owned();
    let before = sink.frames().len();

    block_on(backend.resume_session(
        &mut state,
        &request(
            2,
            "session/resume",
            json!({"sessionId": session_id, "replayFrom": {"type": "start"}}),
        ),
    ))
    .expect("the resume is answered");

    let frames = frames_after(&sink, before);
    let at = |found: &dyn Fn(&Value) -> bool| {
        frames
            .iter()
            .position(found)
            .unwrap_or_else(|| panic!("no such frame in {frames:#?}"))
    };
    let complete = at(&|frame| frame["params"]["update"]["sessionUpdate"] == "replay_complete");
    let idle = at(&|frame| frame["params"]["update"]["state"] == "idle");
    let response = at(&|frame| frame["id"] == 2);
    assert!(complete < idle && idle < response, "{frames:#?}");

    let before = sink.frames().len();
    block_on(backend.resume_session(
        &mut state,
        &request(
            3,
            "session/resume",
            json!({"sessionId": session_id, "replayFrom": {"type": "message"}}),
        ),
    ))
    .expect("the refusal is answered");
    assert_eq!(
        frames_after(&sink, before)[0]["error"]["code"],
        crate::jsonrpc::error_code::INVALID_PARAMS
    );
}

#[test]
fn the_web_core_still_names_itself_when_a_method_is_not_available() {
    let backend = WasmSessionBackend::new(MemoryStore::default());
    assert_eq!(
        <WasmSessionBackend<MemoryStore> as SessionBackend<OfflineTransport>>::unsupported_message(&backend),
        "Method not available in the web core yet"
    );
}

#[test]
fn the_typed_session_id_result_keeps_the_bytes_of_the_json_macro() {
    let id = "sess-\u{e9}\"q\"";
    let typed = serde_json::to_value(SessionIdResult { session_id: id }).unwrap();
    assert_eq!(typed.to_string(), json!({ "sessionId": id }).to_string());
}

fn adopted_record() -> trogonai_harness_session::adopted_transcript::AdoptedTranscriptRecord {
    trogonai_harness_session::adopted_transcript::AdoptedTranscriptRecord::new(
        "transcript-123.txt",
        3,
        trogonai_harness_types::ContentHash::of(b"old"),
        NonZeroU64::MIN,
    )
    .unwrap()
}

#[test]
fn history_window_wasm_turn_writer_retires_adoption_only_after_successful_compaction() {
    for refuse in [false, true] {
        let sink = Collected::default();
        let mut state = initialized_state(sink.clone());
        let backend = WasmSessionBackend::new(MemoryStore::default());
        let id = new_session(&backend, &mut state, &sink);
        let active = state.active_session.clone().unwrap();
        let mut session = active.wasm.borrow().clone().unwrap();
        let mut writer = WasmTurnWriter::new(&mut session, backend.store());
        let tracer = &state.host.tracer;
        block_on(writer.append_event(SessionUpdate::TranscriptAdopted(Box::new(adopted_record())), 10, tracer))
            .unwrap();
        block_on(writer.append_event(
            SessionUpdate::HistoryTurnCommitted(trogonai_harness_session::event_log::HistoryTurnCommitted {
                turn: HistoryTurn::from(AssistantHistoryTurn::new(UserTurn::new("input"), "answer")),
                total_input_tokens: 7,
                total_output_tokens: 3,
                work_id: None,
                conversation_language: writer.state().conversation_language.clone(),
            }),
            11,
            tracer,
        ))
        .unwrap();
        let before = backend.store().stored(&id).unwrap();
        assert_eq!(before.state.adopted_transcript.current(), Some(&adopted_record()));
        assert!(
            block_on(writer.commit_context_compaction(
                CompactedSummaryHistoryTurn::new("wrong counts", 0, 1),
                None,
                None,
                12,
                tracer,
            ))
            .is_err()
        );
        assert_eq!(backend.store().stored(&id).unwrap(), before);
        if refuse {
            backend.store().refuse();
        }
        let result = block_on(writer.commit_context_compaction(
            CompactedSummaryHistoryTurn::new("summary", 1, 1),
            None,
            None,
            12,
            tracer,
        ));
        let stored = backend.store().stored(&id).unwrap();
        if refuse {
            assert!(result.is_err());
            assert_eq!(stored, before);
        } else {
            result.unwrap();
            assert!(stored.state.adopted_transcript.is_empty());
            assert_eq!(stored.state.total_input_tokens, 7);
            assert_eq!(stored.state.total_output_tokens, 3);
        }
        assert_eq!(writer.state(), &stored.state);
    }
}

#[test]
fn history_window_wasm_runtime_retires_only_the_adoption_before_the_new_checkpoint() {
    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let mut history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("input"),
        "answer",
    ))]);
    active
        .runtime
        .borrow_mut()
        .restore_shared_history(Arc::new(history.turns().to_vec()), 0)
        .unwrap();
    active
        .wasm
        .borrow_mut()
        .as_mut()
        .unwrap()
        .state
        .adopted_transcript
        .record(adopted_record());
    block_on(commit_wasm_session(backend.store(), &active, &state.host)).expect("ordinary append");
    assert!(
        backend
            .store()
            .stored(&id)
            .unwrap()
            .state
            .adopted_transcript
            .current()
            .is_some()
    );
    let before = backend.store().stored(&id).unwrap();
    active
        .runtime
        .borrow_mut()
        .restore_shared_history(Arc::new(history.turns().to_vec()), 1)
        .unwrap();
    assert!(matches!(
        block_on(commit_wasm_session(backend.store(), &active, &state.host)),
        Err(WasmCommitError::InvalidHistory)
    ));
    assert_eq!(backend.store().stored(&id).unwrap(), before);
    history
        .compact(CompactedSummaryHistoryTurn::new("summary", 1, 1), None, None)
        .unwrap();
    active
        .runtime
        .borrow_mut()
        .restore_shared_history(Arc::new(history.turns().to_vec()), history.context_start())
        .unwrap();
    backend.store().refuse();
    assert!(block_on(commit_wasm_session(backend.store(), &active, &state.host)).is_err());
    assert_eq!(backend.store().stored(&id).unwrap(), before);
    assert_eq!(active.wasm.borrow().as_ref().unwrap().state, before.state);
    backend.store().refusing.set(false);
    block_on(
        active
            .history_turn_committer
            .commit_context_history(&active, &state.host),
    )
    .expect("compaction");
    assert!(backend.store().stored(&id).unwrap().state.adopted_transcript.is_empty());
    active
        .wasm
        .borrow_mut()
        .as_mut()
        .unwrap()
        .state
        .adopted_transcript
        .record(adopted_record());
    block_on(commit_wasm_session(backend.store(), &active, &state.host)).expect("new adoption");
    assert_eq!(
        backend.store().stored(&id).unwrap().state.adopted_transcript.current(),
        Some(&adopted_record())
    );
}

#[test]
fn portable_contract_keeps_baseline_and_claims_and_refuses_relaxation_on_reopen() {
    use trogonai_harness_session::task_contract::TaskContractRecord;
    use trogonai_harness_types::ContentHash;
    use trogonai_harness_types::contract::{Baseline, TaskContract};

    let sink = Collected::default();
    let mut state = initialized_state(sink.clone());
    let backend = WasmSessionBackend::new(MemoryStore::default());
    let id = new_session(&backend, &mut state, &sink);
    let active = state.active_session.clone().unwrap();
    let terms = |budget| {
        TaskContract::from_json(
            &json!({
                "id":"trial","goal":"g","checks":[{"id":"t","run":["verify"]}],"max_attempts":budget
            })
            .to_string(),
        )
        .unwrap()
    };
    let baseline = Baseline::new([("config".to_owned(), ContentHash::of(b"original"))]);
    let record = TaskContractRecord::new(terms(2), baseline, 1);
    block_on(active.persist_task_contract(&state.host, record.clone())).unwrap();
    assert_eq!(
        backend.store().stored(&id).unwrap().state.task_contract.current(),
        Some(&record)
    );

    let loaded = Collected::default();
    let mut reopened = initialized_state(loaded);
    block_on(backend.load_session(&mut reopened, &request(2, "session/load", json!({"sessionId":id})))).unwrap();
    let session = reopened.active_session.unwrap();
    *session.contract_request.borrow_mut() = Some(terms(3));
    for _ in 0..2 {
        let error = block_on(session.start_task_contract(&reopened.host, std::path::Path::new("/work"))).unwrap_err();
        assert!(error.contains("ContractConflict"), "{error}");
        assert!(!session.contract_started.get());
    }
    assert!(
        block_on(session.persist_task_contract(
            &reopened.host,
            TaskContractRecord::new(terms(2), record.baseline().clone(), 0)
        ))
        .is_err()
    );
    assert_eq!(
        backend.store().stored(&id).unwrap().state.task_contract.current(),
        Some(&record)
    );
}
