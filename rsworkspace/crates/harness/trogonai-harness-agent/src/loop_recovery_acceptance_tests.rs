use super::*;

use std::cell::{Cell, RefCell};
use std::sync::atomic::AtomicU8;

use trogonai_harness_contracts::provider::{Delivery, NetworkFailure, NetworkFailureCause};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, Entropy, Mode};
use trogonai_harness_session::durable_state::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::event_log::{Event, HistoryTurnCommitted, RecoveryCheckpointSet};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::native_writable::NativeWritableSession;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::ToolCall;

use crate::portable_journal::{Journal, JournalEvent, JournalProgress, JournalTurnId};
use crate::runtime_deps::{CheckpointNotKeptError, RecoveryCheckpointStore};
use trogonai_harness_gateway::GatewayProvider;
use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};

const SENTINEL: &str = "The later answer must remain unused after stalled recovery.";
const PARTIAL: &str = "Verified evidence before the connection stopped.";

pub(super) struct ScriptedRecovery {
    attempts: Mutex<VecDeque<Vec<Result<StreamEvent, ProviderError>>>>,
    requests: Mutex<Vec<ProviderRequest>>,
    initial_failure: Mutex<Option<ProviderError>>,
}

impl ScriptedRecovery {
    pub(super) fn with(attempts: Vec<Vec<Result<StreamEvent, ProviderError>>>) -> Arc<Self> {
        Arc::new(Self {
            attempts: Mutex::new(attempts.into()),
            requests: Mutex::default(),
            initial_failure: Mutex::default(),
        })
    }

    pub(super) fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub(super) fn requests(&self) -> std::sync::MutexGuard<'_, Vec<ProviderRequest>> {
        self.requests.lock().unwrap()
    }
}

#[async_trait]
impl StreamProvider for ScriptedRecovery {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        if let Some(error) = self.initial_failure.lock().unwrap().take() {
            return Err(error);
        }
        let events = self
            .attempts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadRequest("unexpected request beyond the finite script".into()))?;
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Sequence(AtomicU8);

impl Entropy for Sequence {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(self.0.fetch_add(1, Ordering::Relaxed));
    }
}

pub(super) struct StoredTurn<'a> {
    native: futures_util::lock::Mutex<NativeWritableSession>,
    rig: &'a Rig,
    clock: Arc<dyn Clock>,
    timer: FixedTimer,
    entropy: Sequence,
    cancel: trogonai_harness_host::CancelToken,
    tracer: Arc<Tracer>,
    checkpoints: RefCell<Vec<trogonai_harness_session::RecoveryCheckpoint>>,
    refuse_clear: Cell<bool>,
    pub(super) refuse_history: Cell<bool>,
    journal_intents: Cell<bool>,
    intent_calls: RefCell<Vec<Vec<ToolCall>>>,
    intent_journal: Arc<trogonai_harness_host::memory::MemoryJournalStore>,
    /// The checkpoint a process that died now would leave behind.
    latest: Arc<Mutex<Option<trogonai_harness_session::RecoveryCheckpoint>>>,
}

impl<'a> StoredTurn<'a> {
    pub(super) fn new(rig: &'a Rig, config: &RuntimeConfig) -> Self {
        let clock = rig.clock.clone();
        let clock_handle: Arc<dyn Clock> = Arc::new(clock.clone());
        let timer = FixedTimer::on(clock);
        let entropy = Sequence(AtomicU8::new(1));
        let tracer = Arc::new(Tracer::disabled());
        let home = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
        let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), "/home/test", OpenMode::Writable))
            .expect("native session root");
        let state = DurableSessionState::new(
            trogonai_harness_types::SessionId::new("loop-recovery").unwrap(),
            WorkspaceRoot::new("/w").unwrap(),
            trogonai_harness_types::UnixMillis::new(0),
            DurableSessionPreferences::new(ModelId::new("r-model").unwrap()),
        );
        let mut loaded = futures_executor::block_on(root.start_conversation_session(
            state,
            &Options::default(),
            &SessionHost {
                clock: &clock_handle,
                timer: &timer,
                entropy: &entropy,
                cancel: &config.cancel,
                tracer: &tracer,
            },
        ))
        .expect("native conversation");
        futures_executor::block_on(
            trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut loaded),
        )
        .expect("native result storage");
        Self {
            native: futures_util::lock::Mutex::new(NativeWritableSession::from_conversation(loaded)),
            rig,
            clock: clock_handle,
            timer,
            entropy,
            cancel: config.cancel.clone(),
            tracer,
            checkpoints: RefCell::default(),
            refuse_clear: Cell::new(false),
            refuse_history: Cell::new(false),
            journal_intents: Cell::new(false),
            intent_calls: RefCell::default(),
            intent_journal: Arc::default(),
            latest: Arc::default(),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    async fn append(&self, event: Event) -> Result<(), String> {
        self.native
            .lock()
            .await
            .append_event(
                event,
                trogonai_harness_types::UnixMillis::new(0),
                FailedTailDisposition::RollbackBeforeAdapterContinue,
                &Options::default(),
                &self.host(),
            )
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub(super) async fn persisted(&self) -> DurableSessionState {
        let native = self.native.lock().await;
        trogonai_harness_session::conversation_storage::load_conversation_state_if_present(
            native.store(),
            native.active_id(),
        )
        .await
        .expect("read actual persisted state")
        .expect("conversation exists")
    }
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for StoredTurn<'_> {
    fn journals_progress(&self) -> bool {
        self.journal_intents.get()
    }

    async fn tool_intent(
        &self,
        checkpoint: trogonai_harness_session::RecoveryCheckpoint,
        calls: &[ToolCall],
    ) -> Result<(), CheckpointNotKeptError> {
        let id = trogonai_harness_host::journal::JournalId::new("canonical-intent").unwrap();
        let mut journal = Journal::open(self.intent_journal.clone(), id.clone()).await.unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(JournalProgress {
                checkpoint,
                placed: Vec::new(),
                model: None,
                turn_id: Some(JournalTurnId::new("canonical-turn").unwrap()),
            })))
            .await
            .unwrap();
        journal.append(JournalEvent::ToolIntent(calls.to_vec())).await.unwrap();
        journal.snapshot().await.unwrap();
        let reopened = Journal::open(self.intent_journal.clone(), id).await.unwrap();
        let stored: Vec<_> = reopened
            .state()
            .open_turn()
            .unwrap()
            .ambiguous_calls()
            .cloned()
            .collect();
        assert_eq!(stored, calls, "durable journal intent must match admission");
        self.intent_calls.borrow_mut().push(stored);
        Ok(())
    }

    async fn set(
        &self,
        checkpoint: trogonai_harness_session::RecoveryCheckpoint,
    ) -> Result<(), CheckpointNotKeptError> {
        self.append(Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
            checkpoint,
        })))
        .await
        .map_err(CheckpointNotKeptError::new)?;
        let checkpoint = self
            .persisted()
            .await
            .recovery_checkpoint
            .expect("durable checkpoint was written");
        *self.latest.lock().unwrap() = Some(checkpoint.clone());
        self.checkpoints.borrow_mut().push(checkpoint);
        Ok(())
    }

    async fn clear(&self) -> Result<(), CheckpointNotKeptError> {
        if self.refuse_clear.get() {
            return Err(CheckpointNotKeptError::new("the session store refused the clear"));
        }
        self.append(Event::RecoveryCheckpointCleared)
            .await
            .map_err(CheckpointNotKeptError::new)?;
        *self.latest.lock().unwrap() = None;
        Ok(())
    }
}

#[async_trait(?Send)]
impl TurnClosing for StoredTurn<'_> {
    async fn finalize_turn(
        &self,
        turn: TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        self.rig.closing.finalize_turn(turn, outcome, disposition).await
    }

    async fn propagate_history_turn(&self, mut turn: HistoryTurn) -> Result<(), TurnClosingError> {
        if self.refuse_history.get() {
            return Err(TurnClosingError::new("the session refused interrupted history"));
        }
        self.native
            .lock()
            .await
            .prepare_history_turn_for_commit(&mut turn)
            .await
            .map_err(|error| TurnClosingError::new(error.to_string()))?;
        self.append(Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: Default::default(),
            total_input_tokens: 0,
            total_output_tokens: 0,
            work_id: None,
            turn,
        }))
        .await
        .map_err(TurnClosingError::new)
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        self.rig.closing.publish_finished_prompt(finished).await
    }
}

fn run_recording(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    provider: &Arc<ScriptedRecovery>,
    storage: &StoredTurn<'_>,
) -> Result<(), TurnExecutionError> {
    run_recording_with_tools(rig, config, job, provider, storage, None)
}

pub(super) fn run_recording_with_tools(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    provider: &Arc<ScriptedRecovery>,
    storage: &StoredTurn<'_>,
    tool_override: Option<&ToolDispatchSeams<'_>>,
) -> Result<(), TurnExecutionError> {
    run_recording_with_controls(
        rig,
        config,
        job,
        provider,
        storage,
        tool_override,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: None,
            telemetry: None,
        },
    )
}

pub(super) struct RunControls<'a> {
    pub surface: &'a dyn SurfaceContext,
    pub parent: Option<&'a dyn ParentTurnContext>,
    pub usage: Option<&'a dyn crate::runtime_deps::UsageTally>,
    pub telemetry: Option<&'a crate::turn_telemetry::TurnTelemetry>,
}

pub(super) fn run_recording_with_controls(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    provider: &Arc<ScriptedRecovery>,
    storage: &StoredTurn<'_>,
    tool_override: Option<&ToolDispatchSeams<'_>>,
    controls: RunControls<'_>,
) -> Result<(), TurnExecutionError> {
    run_provider_controls(rig, config, job, provider.clone(), storage, tool_override, controls)
}

fn run_provider_controls(
    rig: &Rig,
    config: &RuntimeConfig,
    job: &QueuedPrompt,
    provider: Arc<dyn StreamProvider>,
    storage: &StoredTurn<'_>,
    tool_override: Option<&ToolDispatchSeams<'_>>,
    controls: RunControls<'_>,
) -> Result<(), TurnExecutionError> {
    let provider = Serving(provider);
    let mut accounting = TurnAccounting {
        clock: &rig.clock,
        origin: CallOrigin::default(),
        cancel: &config.cancel,
        observation: None,
        telemetry: controls.telemetry,
        network: Some(&*rig.network),
    };
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
        let tools = tool_override.unwrap_or(tools);
        futures_executor::block_on(run_prompt(
            TurnRunSeams {
                capabilities: &rig.catalog,
                surface: controls.surface,
                parent: controls.parent,
                providers: &provider,
                credential: TurnCredential {
                    active: Credential::new("secret").unwrap().into(),
                    source: None,
                    account_id: None,
                    bound_host_provider: None,
                    refresher: None,
                },
                accounting: &mut accounting,
                checkpoints: Some(storage),
                failed_prompt_restorer: Some(rig),
                session_writer: None,
                advisor: None,
                clock: &rig.clock,
                timer: &rig.timer,
                text: &rig.said,
                notices: &rig.heard,
                errors: &rig.refusals,
                statuses: &rig.screen,
                rows: &rig.rows,
                describer: &rig.describer,
                registry: &rig.registry,
                diff_markers: &rig.markers,
                progress: Some(&rig.tokens),
                semantic: None,
                usage: controls.usage,
                rejected: None,
                failed: None,
                full_detail: None,
                inner_usage: None,
                activity: None,
                preparation: OutputPreparation {
                    store_available: false,
                    limit: trogonai_harness_tooling::limits::OutputLimit::DEFAULT,
                },
                closing: storage,
                lifecycle: LifecycleContext::new(&rig.view, &rig.scope),
                tools,
                tracer: &rig.tracer,
                context: TraceContext::default(),
                steering: None,
                subagent_status_renderer: None,
            },
            TurnRun {
                config,
                job,
                context_enabled: false,
                images: &VerifiedAttachments::none(),
                vision_tool_registered: false,
                offered_tools: rig.registry.tools().map(|tool| tool.spec().clone()).collect(),
            },
        ))
    })
}

pub(super) fn terminal(content: &str) -> Vec<Result<StreamEvent, ProviderError>> {
    vec![
        Ok(StreamEvent::Content(content.into())),
        Ok(StreamEvent::Finished(Box::new(answering(
            Some(content),
            FinishReason::Stop,
        )))),
    ]
}

pub(super) fn fault(cause: NetworkFailureCause, text: Option<&str>) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events = Vec::new();
    if let Some(text) = text {
        events.push(Ok(StreamEvent::Content(text.into())));
    }
    events.push(Err(ProviderError::Transport {
        message: "controlled stream interruption".into(),
        failure: NetworkFailure {
            cause,
            delivery: Delivery::PossiblySent,
        },
    }));
    events
}

const STALL_SCRIPT: usize = 64;

fn stalling(cause: NetworkFailureCause, text: Option<&str>) -> Vec<Vec<Result<StreamEvent, ProviderError>>> {
    (0..STALL_SCRIPT).map(|_| fault(cause, text)).collect()
}

fn assert_waited_out_the_stall_window(rig: &Rig, provider: &ScriptedRecovery, since: SystemTime) {
    let quiet = rig.clock.now().duration_since(since).unwrap();
    assert!(
        crate::recovery::StallWindow::DEFAULT.has_passed(quiet),
        "recovery gave up after {quiet:?}, inside the stall window"
    );
    assert!(provider.request_count() > 3);
    assert!(provider.request_count() < STALL_SCRIPT);
}

fn assert_stall_is_the_final_status(rig: &Rig) {
    let latest = rig
        .screen
        .latest
        .lock()
        .unwrap()
        .clone()
        .expect("the stalled turn leaves a status up");
    assert_eq!(
        latest.required_action,
        trogonai_harness_types::ModelRecoveryRequiredAction::SurfaceStall,
        "{latest:?}"
    );
}

fn assert_stalled(cause: NetworkFailureCause, text: Option<&str>) {
    let rig = Rig::new();
    let config = a_config();
    assert_eq!(config.steps.limit, trogonai_harness_config::MaxAgentSteps::Unbounded);
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = stalling(cause, text);
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    let started = rig.clock.now();

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_waited_out_the_stall_window(&rig, &provider, started);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.traced().contains("outcome_kind=recovery_stalled"),
        "{}",
        rig.traced()
    );
    assert_stall_is_the_final_status(&rig);
    assert!(!rig.said.text().contains(SENTINEL));
    let state = futures_executor::block_on(storage.persisted());
    assert!(
        state.recovery_checkpoint.is_none(),
        "terminal stall must not leave an automatically resumable checkpoint"
    );
    if let Some(text) = text {
        assert!(rig.said.text().contains(text));
        assert!(
            state
                .history
                .turns()
                .iter()
                .any(|turn| turn.assistant_text().is_some_and(|partial| partial.contains(text))),
            "partial output must remain durable"
        );
    }
}

#[test]
fn repeated_connectivity_failures_stop_under_the_native_unbounded_step_default() {
    assert_stalled(NetworkFailureCause::ConnectivityLost, None);
}

#[test]
fn repeated_liveness_timeouts_stop_under_the_native_unbounded_step_default() {
    assert_stalled(NetworkFailureCause::StreamStalled, None);
}

#[test]
fn repeated_partial_timeouts_preserve_the_visible_source_when_recovery_stalls() {
    assert_stalled(NetworkFailureCause::StreamStalled, Some(PARTIAL));
}

#[test]
fn a_connectivity_outage_of_a_few_seconds_is_ridden_out_to_a_real_answer() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (0..4)
        .map(|_| fault(NetworkFailureCause::ConnectivityLost, None))
        .collect::<Vec<_>>();
    attempts.push(terminal("Answer after the outage."));
    let provider = ScriptedRecovery::with(attempts);
    let started = rig.clock.now();

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    let outage = rig.clock.now().duration_since(started).unwrap();
    assert!(!crate::recovery::StallWindow::DEFAULT.has_passed(outage));
    assert_eq!(provider.request_count(), 5);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("Answer after the outage."));
    assert!(!rig.traced().contains("outcome_kind=recovery_stalled"));
}

#[test]
fn a_stall_around_a_provider_tool_that_may_have_run_pauses_for_inspection() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (0..STALL_SCRIPT)
        .map(|_| {
            vec![
                Ok(StreamEvent::ToolCallStarted {
                    id: trogonai_harness_types::ToolCallId::new("provider-search").unwrap(),
                    name: trogonai_harness_types::ToolName::new("exa_search").unwrap(),
                }),
                Err(ProviderError::Transport {
                    message: "controlled stream interruption".into(),
                    failure: NetworkFailure {
                        cause: NetworkFailureCause::StreamStalled,
                        delivery: Delivery::PossiblySent,
                    },
                }),
            ]
        })
        .collect::<Vec<_>>();
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    let started = rig.clock.now();

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_waited_out_the_stall_window(&rig, &provider, started);
    assert!(!rig.ended().contains(&TurnPresentationOutcome::Failed));
    assert!(!rig.ended().contains(&TurnPresentationOutcome::Completed));
    assert!(!rig.traced().contains("outcome_kind=recovery_stalled"));
    let state = futures_executor::block_on(storage.persisted());
    let checkpoint = state
        .recovery_checkpoint
        .expect("the uncertain tool keeps its checkpoint for inspection");
    assert_eq!(
        checkpoint.tool_state,
        trogonai_harness_session::RecoveryToolState::Uncertain
    );
    let latest = rig.screen.latest.lock().unwrap().clone().unwrap();
    assert_eq!(
        latest.required_action,
        trogonai_harness_types::ModelRecoveryRequiredAction::InspectUncertainTool
    );
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn a_turn_that_spends_its_attempts_on_transient_failures_can_be_resumed() {
    let rig = Rig::new();
    let mut config = a_config();
    config.gateway.max_provider_attempts = crate::recovery::MAX_PROVIDER_ATTEMPTS;
    let storage = StoredTurn::new(&rig, &config);
    let attempts = (0..crate::recovery::MAX_PROVIDER_ATTEMPTS)
        .map(|_| fault(NetworkFailureCause::TransportInterrupted, None))
        .collect::<Vec<_>>();
    let provider = ScriptedRecovery::with(attempts);

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_eq!(
        provider.request_count(),
        crate::recovery::MAX_PROVIDER_ATTEMPTS as usize
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Paused]);
    assert!(!rig.traced().contains("outcome_kind=recovery_stalled"));
    let checkpoint = futures_executor::block_on(storage.persisted())
        .recovery_checkpoint
        .expect("a turn that ran out of attempts keeps where it stood");
    assert_eq!(checkpoint.attempts.remaining(), 0);

    let mut resumed = a_named_job();
    resumed.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint,
        source_already_presented: false,
    });
    let answer = ScriptedRecovery::with(vec![terminal("Resumed answer.")]);
    run_recording(&rig, &config, &resumed, &answer, &storage).unwrap();

    assert_eq!(answer.request_count(), 1);
    assert_eq!(
        rig.ended(),
        [TurnPresentationOutcome::Paused, TurnPresentationOutcome::Completed]
    );
    assert!(rig.said.text().contains("Resumed answer."));
    assert!(
        futures_executor::block_on(storage.persisted())
            .recovery_checkpoint
            .is_none()
    );
}

#[test]
fn a_checkpoint_that_cannot_be_cleared_still_hands_the_prompt_back() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    storage.refuse_clear.set(true);
    let provider = ScriptedRecovery::with(vec![Vec::new()]);
    let job = a_named_job();

    let outcome = run_recording(&rig, &config, &job, &provider, &storage);

    assert!(outcome.is_err(), "the refused clear must surface");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert_eq!(
        rig.restored_prompts.lock().unwrap().as_slice(),
        std::slice::from_ref(&job.prompt)
    );
}

#[test]
fn a_single_connectivity_or_timeout_failure_still_recovers_to_a_real_answer() {
    for cause in [
        NetworkFailureCause::ConnectivityLost,
        NetworkFailureCause::StreamStalled,
    ] {
        let rig = Rig::new();
        let config = a_config();
        let storage = StoredTurn::new(&rig, &config);
        let provider = ScriptedRecovery::with(vec![fault(cause, None), terminal("Recovered answer.")]);
        run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
        assert_eq!(provider.request_count(), 2);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert!(rig.said.text().contains("Recovered answer."));
    }
}

#[test]
fn repeated_timeouts_with_growing_deduplicated_content_keep_recovering() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (1..=5)
        .map(|length| fault(NetworkFailureCause::StreamStalled, Some(&"evidence ".repeat(length))))
        .collect::<Vec<_>>();
    attempts.push(terminal("Verified completion."));
    let provider = ScriptedRecovery::with(attempts);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 6);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("Verified completion."));
    assert!(!rig.traced().contains("outcome_kind=recovery_stalled"));
}

#[test]
fn finished_without_a_finish_reason_is_bounded_and_never_becomes_empty_success() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (0..STALL_SCRIPT)
        .map(|_| vec![Ok(StreamEvent::Finished(Box::default()))])
        .collect::<Vec<_>>();
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(
        provider.request_count(),
        crate::recovery::MAX_PROVIDER_ATTEMPTS as usize
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Paused]);
    assert!(!rig.said.text().contains(SENTINEL));
    assert!(
        futures_executor::block_on(storage.persisted())
            .recovery_checkpoint
            .is_some()
    );
}

#[test]
fn an_eof_without_finished_preserves_partial_text_and_is_not_retried_as_a_complete_answer() {
    let rig = Rig::new();
    let mut config = a_config();
    config.gateway.max_provider_attempts = 3;
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (0..4)
        .map(|_| vec![Ok(StreamEvent::Content(PARTIAL.into()))])
        .collect::<Vec<_>>();
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 1);
    assert!(!rig.ended().contains(&TurnPresentationOutcome::Completed));
    assert!(rig.said.text().contains(PARTIAL));
    let checkpoints = storage.checkpoints.borrow();
    assert!(checkpoints.iter().any(|checkpoint| {
        checkpoint
            .assistant_source
            .as_str()
            .is_some_and(|text| text.contains(PARTIAL))
    }));
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn an_empty_eof_without_finished_is_a_failed_turn_with_a_durable_explanation() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![Vec::new(), terminal(SENTINEL)]);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let state = futures_executor::block_on(storage.persisted());
    assert_eq!(state.history.turns().len(), 1);
    assert!(
        state.history.turns()[0]
            .assistant_text()
            .is_some_and(|text| !text.trim().is_empty() && text.len() < 512)
    );
    assert!(state.recovery_checkpoint.is_none());
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn a_no_content_bad_request_keeps_the_http_refusal_ending() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![terminal(SENTINEL)]);
    *provider.initial_failure.lock().unwrap() = Some(ProviderError::BadRequest("unknown request field".into()));
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains("outcome_kind=http_error"));
    assert!(!rig.traced().contains("outcome_kind=stream_interrupted"));
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn a_request_the_provider_refused_leaves_no_checkpoint_for_the_next_prompt_to_keep() {
    let rig = Rig::new();
    let mut config = a_config();
    config.preamble.turn_guidance = "leave the tests alone".to_owned();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![terminal(SENTINEL)]);
    *provider.initial_failure.lock().unwrap() = Some(ProviderError::BadRequest("the input was rejected".into()));

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        !storage.checkpoints.borrow().is_empty(),
        "the turn kept a checkpoint before the request was refused"
    );
    // A checkpoint left behind would be kept as an interrupted turn when the next
    // prompt arrives, and every later request would carry the refused input.
    let state = futures_executor::block_on(storage.persisted());
    assert_eq!(state.recovery_checkpoint, None);
    // Nor may the guidance every turn is admitted with keep the input in history.
    assert_eq!(state.history.turns(), []);
}

#[test]
fn a_request_refused_inside_its_reply_leaves_no_checkpoint_for_the_next_prompt_to_keep() {
    let filtered = answering(None, FinishReason::ContentFilter);
    let rejected = ProviderCompletion {
        provider_failure_cause: Some(trogonai_harness_types::ProviderFailureCause::NonRetryable),
        ..answering(None, FinishReason::ProviderError)
    };
    for refusal in [filtered, rejected] {
        let rig = Rig::new();
        let mut config = a_config();
        config.preamble.turn_guidance = "leave the tests alone".to_owned();
        let storage = StoredTurn::new(&rig, &config);
        let reason = refusal.finish_reason;
        let provider = ScriptedRecovery::with(vec![
            vec![Ok(StreamEvent::Finished(Box::new(refusal)))],
            terminal(SENTINEL),
        ]);

        run_recording(&rig, &config, &a_named_job(), &provider, &storage).expect_err("a refused reply ends the turn");

        assert_eq!(provider.request_count(), 1, "{reason:?}");
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed], "{reason:?}");
        assert!(
            !storage.checkpoints.borrow().is_empty(),
            "the turn kept a checkpoint before the request was refused: {reason:?}"
        );
        let state = futures_executor::block_on(storage.persisted());
        assert_eq!(state.recovery_checkpoint, None, "{reason:?}");
        assert_eq!(state.history.turns(), [], "{reason:?}");
    }
}

#[test]
fn a_refused_credential_keeps_its_checkpoint_for_after_the_person_signs_in() {
    let rig = Rig::new();
    let mut config = a_config();
    config.preamble.turn_guidance = "leave the tests alone".to_owned();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![terminal(SENTINEL)]);
    *provider.initial_failure.lock().unwrap() = Some(ProviderError::Unauthorized("the key was revoked".into()));

    let _ = run_recording(&rig, &config, &a_named_job(), &provider, &storage);

    assert!(
        futures_executor::block_on(storage.persisted())
            .recovery_checkpoint
            .is_some(),
        "the request may be fine once the credential is renewed"
    );
}

#[test]
fn a_no_content_malformed_provider_failure_keeps_its_safe_actionable_diagnostic() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![terminal(SENTINEL)]);
    *provider.initial_failure.lock().unwrap() = Some(ProviderError::Malformed(format!(
        "unsupported response format\u{1b}[2J sk-abcdefghijklmnopqrstuvwx {}",
        "x".repeat(4096)
    )));
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let state = futures_executor::block_on(storage.persisted());
    assert_eq!(state.history.turns().len(), 1);
    let text = state.history.turns()[0].assistant_text().unwrap();
    assert!(text.contains("unsupported response format"), "{text}");
    assert!(text.contains("[redacted]"), "{text}");
    assert!(!text.contains("abcdefghijklmnopqrstuvwx"));
    assert!(!text.contains('\u{1b}'));
    assert!(text.len() < 512, "{}", text.len());
    assert!(rig.traced().contains("outcome_kind=provider_error"));
    assert!(!rig.traced().contains("outcome_kind=stream_interrupted"));
    assert!(state.recovery_checkpoint.is_none());
    assert!(!rig.said.text().contains(SENTINEL));
}

fn malformed(text: Option<&str>, input_tokens: u64) -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events = Vec::new();
    if let Some(text) = text {
        events.push(Ok(StreamEvent::Content(text.into())));
    }
    events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(input_tokens),
            output_tokens: Some(1),
            ..Default::default()
        },
        provider_failure_cause: Some(trogonai_harness_types::ProviderFailureCause::MalformedAnswer),
        provider_failure_detail: Some("invalid chat completions tool name".to_owned()),
        ..answering(None, FinishReason::ProviderError)
    }))));
    events
}

/// A malformed answer whose tool call had already been announced.
fn malformed_call() -> Vec<Result<StreamEvent, ProviderError>> {
    let mut events = malformed(None, 5);
    events.insert(
        0,
        Ok(StreamEvent::ToolCallStarted {
            id: trogonai_harness_types::ToolCallId::new("malformed-call").unwrap(),
            name: trogonai_harness_types::ToolName::new("peek_file").unwrap(),
        }),
    );
    events
}

fn run_counting_replies(
    rig: &Rig,
    config: &RuntimeConfig,
    provider: &Arc<ScriptedRecovery>,
    storage: &StoredTurn<'_>,
) -> Vec<Option<u64>> {
    let reports = ReplyUsageRecorder::default();
    run_recording_with_controls(
        rig,
        config,
        &a_named_job(),
        provider,
        storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: Some(&reports),
            telemetry: None,
        },
    )
    .unwrap();
    let reports = reports.0.lock().unwrap();
    reports.iter().map(|usage| usage.input_tokens).collect()
}

#[test]
fn a_malformed_answer_is_asked_again_with_the_reason_and_both_replies_are_counted() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![malformed(None, 5), terminal("The real answer.")]);
    let replies = run_counting_replies(&rig, &config, &provider, &storage);

    assert_eq!(provider.request_count(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(replies, [Some(5), None], "the malformed reply was billed too");
    assert_eq!(rig.network_calls().len(), 2);
    let requests = provider.requests();
    let retried = format!("{:?}", requests[1].messages);
    assert!(retried.contains("<malformed_response>"), "{retried}");
    assert!(retried.contains("invalid chat completions tool name"), "{retried}");
    assert!(!retried.contains("network"), "the connection did not drop: {retried}");
    assert!(
        futures_executor::block_on(storage.persisted())
            .recovery_checkpoint
            .is_none()
    );
}

#[test]
fn a_call_announced_by_a_malformed_answer_never_runs() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![malformed_call(), terminal("The real answer.")]);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_eq!(provider.request_count(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(
        !crate::step_dispatch::tests::endings(&rig.rows)
            .contains(&trogonai_harness_types::result::ToolOutcomeKind::Completed)
    );
    let state = futures_executor::block_on(storage.persisted());
    assert!(
        state
            .history
            .turns()
            .iter()
            .filter_map(HistoryTurn::execution)
            .all(|execution| execution.tool_steps.is_empty())
    );
}

#[test]
fn answers_that_stay_malformed_end_the_turn_with_the_reason_after_two_retries() {
    for text in [None, Some(PARTIAL)] {
        let rig = Rig::new();
        let config = a_config();
        let storage = StoredTurn::new(&rig, &config);
        let mut attempts = (0..3).map(|_| malformed(text, 5)).collect::<Vec<_>>();
        attempts.push(terminal(SENTINEL));
        let provider = ScriptedRecovery::with(attempts);
        let replies = run_counting_replies(&rig, &config, &provider, &storage);

        assert_eq!(provider.request_count(), 3, "{text:?}");
        assert_eq!(replies, [Some(5); 3], "{text:?}");
        assert_eq!(rig.network_calls().len(), 3, "{text:?}");
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed], "{text:?}");
        let label = rig.screen.latest.lock().unwrap().clone().expect("a status").label();
        assert!(label.contains("Malformed response"), "{label}");
        assert!(label.contains("invalid chat completions tool name"), "{label}");
        assert!(label.contains("stopped after 3 attempts"), "{label}");
        let state = futures_executor::block_on(storage.persisted());
        assert_eq!(state.history.turns().len(), 1, "{text:?}: the turn is kept");
        assert!(state.recovery_checkpoint.is_none(), "{text:?}");
        assert!(rig.traced().contains("outcome_kind=provider_error"));
        assert!(!rig.said.text().contains(SENTINEL));
    }
}

#[test]
fn an_answered_step_gives_the_next_one_its_own_malformed_retries() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![
        malformed(None, 5),
        malformed(None, 5),
        repeated_provider_read(0),
        malformed(None, 5),
        malformed(None, 5),
        terminal("The real answer."),
    ]);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_eq!(provider.request_count(), 6);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_terminal_stop_cannot_execute_or_complete_a_dangling_local_call() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("dangling", "peek_file")],
        ..answering(None, FinishReason::Stop)
    })))]]);
    let outcome = run_recording(&rig, &config, &a_named_job(), &provider, &storage);
    assert!(matches!(
        outcome,
        Err(TurnExecutionError::Unusable(UnusableAnswer::InvalidToolFinish {
            rejected_calls: 1
        }))
    ));
    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    assert!(
        futures_executor::block_on(storage.persisted())
            .history
            .turns()
            .is_empty()
    );
}

#[test]
fn a_provisional_local_call_followed_by_eof_stays_unexecuted_and_bounded() {
    let rig = Rig::new();
    let mut config = a_config();
    config.gateway.max_provider_attempts = 3;
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = (0..4)
        .map(|_| {
            vec![
                Ok(StreamEvent::ToolCallStarted {
                    id: trogonai_harness_types::ToolCallId::new("unfinished-local-call").unwrap(),
                    name: trogonai_harness_types::ToolName::new("peek_file").unwrap(),
                }),
                Ok(StreamEvent::ToolArguments {
                    id: trogonai_harness_types::ToolCallId::new("unfinished-local-call").unwrap(),
                    chunk: "{".into(),
                }),
            ]
        })
        .collect::<Vec<_>>();
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_eq!(provider.request_count(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        !crate::step_dispatch::tests::endings(&rig.rows)
            .contains(&trogonai_harness_types::result::ToolOutcomeKind::Completed)
    );
    let checkpoints = storage.checkpoints.borrow();
    assert!(
        checkpoints
            .iter()
            .any(|checkpoint| checkpoint.tool_state == trogonai_harness_session::RecoveryToolState::ProvenUnexecuted)
    );
    for checkpoint in &*checkpoints {
        for step in &checkpoint.execution.tool_steps {
            assert!(step.tool_calls.is_empty());
            assert!(step.tool_results.is_empty());
        }
    }
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn network_stall_after_confirmed_provider_work_preserves_one_durable_pair() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let call = trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("confirmed-provider-read").unwrap(),
        trogonai_harness_types::ToolName::new("peek_file").unwrap(),
        "{}".into(),
        "verified provider result".into(),
    );
    let mut attempts = vec![vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![call],
        ..answering(None, FinishReason::ToolCalls)
    })))]];
    attempts.extend(stalling(NetworkFailureCause::StreamStalled, None));
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    let started = rig.clock.now();
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_waited_out_the_stall_window(&rig, &provider, started);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(storage.checkpoints.borrow().iter().any(|checkpoint| {
        checkpoint.execution.tool_steps.iter().any(|step| {
            step.tool_calls.len() == 1
                && step.tool_results.len() == 1
                && step.tool_calls[0].id.as_str() == "confirmed-provider-read"
                && step.tool_results[0].call == step.tool_calls[0].id
        })
    }));
    let state = futures_executor::block_on(storage.persisted());
    let steps = state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps)
        .collect::<Vec<_>>();
    let calls = steps.iter().flat_map(|step| &step.tool_calls).collect::<Vec<_>>();
    let results = steps.iter().flat_map(|step| &step.tool_results).collect::<Vec<_>>();
    assert_eq!((calls.len(), results.len()), (1, 1));
    assert_eq!(calls[0].id, results[0].call);
    assert_eq!(results[0].output, "verified provider result");
    assert!(state.recovery_checkpoint.is_none());
    assert!(!rig.said.text().contains(SENTINEL));
}

#[test]
fn stalled_recovery_after_a_stop_hook_keeps_the_candidate_and_fails_the_turn() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "verify the answer before ending".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let mut attempts = vec![terminal("Retained candidate answer.")];
    attempts.extend(stalling(NetworkFailureCause::StreamStalled, None));
    attempts.push(terminal(SENTINEL));
    let provider = ScriptedRecovery::with(attempts);
    let started = rig.clock.now();
    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();
    assert_waited_out_the_stall_window(&rig, &provider, started);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let state = futures_executor::block_on(storage.persisted());
    let text = state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::assistant_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Retained candidate answer."));
    assert!(!text.contains(SENTINEL));
    assert!(state.recovery_checkpoint.is_none());
    assert!(rig.traced().contains("outcome_kind=recovery_stalled"));
}

fn repeated_provider_read(round: usize) -> Vec<Result<StreamEvent, ProviderError>> {
    let call = trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new(format!("provider-read-{round}")).unwrap(),
        trogonai_harness_types::ToolName::new("peek_file").unwrap(),
        "{}".into(),
        "the same provider result".into(),
    );
    vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![call],
        ..answering(None, FinishReason::ToolCalls)
    })))]
}

#[test]
fn a_resumed_turn_starts_a_fresh_tool_progress_allowance() {
    let rig = Rig::new();
    let mut config = a_config();
    config.gateway.max_provider_attempts = crate::recovery::MAX_PROVIDER_ATTEMPTS;
    let storage = StoredTurn::new(&rig, &config);
    let allowance = crate::tool_progress::ToolProgressPolicy::DEFAULT.stall_limit().get();
    let before_pause = allowance - 2;
    let mut attempts = (0..before_pause).map(repeated_provider_read).collect::<Vec<_>>();
    attempts.extend(
        (0..crate::recovery::MAX_PROVIDER_ATTEMPTS).map(|_| fault(NetworkFailureCause::TransportInterrupted, None)),
    );
    let provider = ScriptedRecovery::with(attempts);

    run_recording(&rig, &config, &a_named_job(), &provider, &storage).unwrap();

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Paused]);
    let checkpoint = futures_executor::block_on(storage.persisted())
        .recovery_checkpoint
        .expect("a turn that ran out of attempts keeps where it stood");
    assert_eq!(checkpoint.execution.tool_steps.len(), before_pause);

    let mut resumed = a_named_job();
    resumed.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint,
        source_already_presented: false,
    });
    let mut attempts = (before_pause..before_pause + allowance)
        .map(repeated_provider_read)
        .collect::<Vec<_>>();
    attempts.push(terminal("Resumed answer."));
    let answer = ScriptedRecovery::with(attempts);
    run_recording(&rig, &config, &resumed, &answer, &storage).unwrap();

    assert_eq!(answer.request_count(), allowance + 1);
    assert_eq!(
        rig.ended(),
        [TurnPresentationOutcome::Paused, TurnPresentationOutcome::Completed]
    );
    assert!(!rig.traced().contains("outcome_kind=tool_progress_stalled"));
    assert!(rig.said.text().contains("Resumed answer."));
}

#[test]
fn a_restarted_reply_refused_as_too_long_sheds_older_history_and_finishes_the_turn() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let provider = ScriptedRecovery::with(vec![
        fault(NetworkFailureCause::StreamStalled, Some(PARTIAL)),
        vec![Err(overflowed())],
        terminal("Recovered after shedding."),
    ]);
    run_recording(&rig, &config, &a_job_with_history(), &provider, &storage).unwrap();
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(sent(&requests[0]).contains("earlier ask 0"));
    assert!(sent(&requests[1]).contains("earlier ask 0"));
    assert!(!sent(&requests[2]).contains("earlier ask 0"));
    assert!(sent(&requests[2]).contains("earlier ask 5"));
    drop(requests);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("Recovered after shedding."));
}

#[derive(Default)]
struct CanonicalShellAdmission(Mutex<Vec<ToolCall>>);

#[async_trait(?Send)]
impl crate::step_run::CallPermission for CanonicalShellAdmission {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        _change: &'grant crate::step_run::CallChange,
        _authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
        _revalidation: Option<&crate::tool_contracts::LivePermissionRevalidation<'grant>>,
        _review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        crate::tool_admission::PermissionRequestFailedError,
    > {
        self.0.lock().unwrap().push(call.clone());
        Ok(
            trogonai_harness_tooling::command_admission::PermissionOutcome::admitted(
                trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
            ),
        )
    }
}

#[test]
fn inferred_shell_actions_are_canonical_before_admission_durable_history_and_replay() {
    let mut rig = Rig::new();
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the shell retains its native terminal owner seam"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    rig.registry.register(shell).unwrap();
    rig.tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("agent,permission,tool")))
        .with_sink(rig.sink.clone());
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    storage.journal_intents.set(true);
    let calls: Vec<_> = [
        ("run", serde_json::json!({"command":"printf canonical", "cwd":"/w"})),
        ("interact", serde_json::json!({"session_id":"shell-r", "chars":"hello"})),
        ("stop", serde_json::json!({"session_id":"shell-r", "force":true})),
    ]
    .into_iter()
    .map(|(id, arguments)| {
        ToolCall::local(
            trogonai_harness_types::ToolCallId::new(id).unwrap(),
            trogonai_harness_types::ToolName::new("shell").unwrap(),
            arguments.to_string(),
        )
    })
    .collect();
    let provider = ScriptedRecovery::with(vec![
        vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: calls.clone(),
            ..answering(None, FinishReason::ToolCalls)
        })))],
        terminal("done"),
    ]);
    let permission = CanonicalShellAdmission::default();
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
        let tools = ToolDispatchSeams {
            permission: &permission,
            surfaces: crate::step_dispatch::SerialCallSurfaces {
                text: tools.surfaces.text,
                diffs: tools.surfaces.diffs,
                commands: tools.surfaces.commands,
                interactive: tools.surfaces.interactive,
                feedback: tools.surfaces.feedback,
                committed: tools.surfaces.committed,
                deferred: tools.surfaces.deferred,
                language: None,
            },
            ..*tools
        };
        run_recording_with_tools(&rig, &config, &a_named_job(), &provider, &storage, Some(&tools)).unwrap();
    });
    let admitted = permission.0.lock().unwrap();
    assert_eq!(admitted.len(), calls.len());
    for call in admitted.iter() {
        let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).unwrap();
        assert_eq!(
            arguments["action"],
            call.id.as_str(),
            "admission must see the inferred action"
        );
        assert!(arguments.get("request").is_none());
    }
    assert_eq!(
        storage.intent_calls.borrow().as_slice(),
        std::slice::from_ref(&*admitted)
    );
    let state = futures_executor::block_on(storage.persisted());
    let stored: Vec<_> = state
        .history
        .turns()
        .iter()
        .flat_map(|turn| turn.execution().unwrap().tool_steps.iter())
        .flat_map(|step| step.tool_calls.iter())
        .cloned()
        .collect();
    assert_eq!(stored, *admitted, "durable semantic calls must match admission");
    let requests = provider.requests();
    let replayed: Vec<_> = requests[1]
        .messages
        .iter()
        .flat_map(Message::tool_calls)
        .cloned()
        .collect();
    assert_eq!(replayed, stored, "the continuation must replay canonical flat calls");
    for call in &calls {
        assert!(
            rig.traced().contains(&format!(
                "call_id={} tool_name=shell args_bytes={}",
                call.id,
                call.arguments_json.len()
            )),
            "returned-call diagnostics must retain the provider argument bytes"
        );
    }
    assert!(
        calls.iter().all(|call| !call.arguments_json.contains("action")),
        "raw provider evidence stays unchanged"
    );
}

#[test]
fn structured_sse_terminal_failures_do_not_spend_a_second_send() {
    for code in ["invalid_request_error", "insufficient_quota"] {
        let rig = Rig::new();
        let config = a_config();
        let storage = StoredTurn::new(&rig, &config);
        let wire = format!(
            "data: {{\"type\":\"error\",\"error\":{{\"code\":\"{code}\",\"message\":\"terminal diagnostic\"}}}}\n\ndata: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"error\"}}}}\n\n"
        );
        let transport = Arc::new(
            ScriptedTransport::new()
                .answering(
                    ScriptedReply::new(200)
                        .header("content-type", "text/event-stream")
                        .body(wire.as_bytes()),
                )
                .answering(
                    ScriptedReply::new(200)
                        .header("content-type", "text/event-stream")
                        .body(b"data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n"),
                ),
        );
        let provider = Arc::new(GatewayProvider::new(
            transport.clone(),
            Credential::new("secret").unwrap(),
        ));
        run_provider_controls(
            &rig,
            &config,
            &a_named_job(),
            provider,
            &storage,
            None,
            RunControls {
                surface: &rig.surface,
                parent: None,
                usage: None,
                telemetry: None,
            },
        )
        .expect_err("a terminal provider failure ends the turn");
        eprintln!("{code}: sends={}, outcome={:?}", transport.sent().len(), rig.ended());
        assert_eq!(transport.sent().len(), 1, "{code}");
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    }
}

#[test]
fn a_terminal_sse_failure_retains_confirmed_provider_results() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let wire = concat!(
        "data: {\"type\":\"text-delta\",\"delta\":\"retained partial\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"confirmed-provider-read\",\"toolName\":\"read_file\",\"input\":{},\"providerExecuted\":true}\n\n",
        "data: {\"type\":\"tool-result\",\"toolCallId\":\"confirmed-provider-read\",\"result\":\"verified provider result\"}\n\n",
        "data: {\"type\":\"error\",\"error\":{\"code\":\"invalid_request_error\",\"message\":\"terminal diagnostic\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n"
    );
    let transport = Arc::new(
        ScriptedTransport::new().answering(
            ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(wire.as_bytes()),
        ),
    );
    run_provider_controls(
        &rig,
        &config,
        &a_named_job(),
        Arc::new(GatewayProvider::new(
            transport.clone(),
            Credential::new("secret").unwrap(),
        )),
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: None,
            telemetry: None,
        },
    )
    .expect_err("a terminal provider failure ends the turn");
    assert_eq!(transport.sent().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let state = futures_executor::block_on(storage.persisted());
    let steps = state
        .history
        .turns()
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.tool_steps)
        .collect::<Vec<_>>();
    let calls = steps.iter().flat_map(|step| &step.tool_calls).collect::<Vec<_>>();
    let results = steps.iter().flat_map(|step| &step.tool_results).collect::<Vec<_>>();
    assert_eq!((calls.len(), results.len()), (1, 1));
    assert_eq!(calls[0].id, results[0].call);
    assert!(results[0].output.contains("verified provider result"));
    assert!(rig.said.text().contains("retained partial"));
}

/// Runs every call by copying the checkpoint in force at that moment, which is
/// the one a process killed during the call would leave behind.
struct ObservesCheckpoint {
    latest: Arc<Mutex<Option<trogonai_harness_session::RecoveryCheckpoint>>>,
    seen: Mutex<Option<trogonai_harness_session::RecoveryCheckpoint>>,
}

#[async_trait(?Send)]
impl crate::runtime_deps::ToolExecutor for ObservesCheckpoint {
    async fn execute(
        &self,
        _request: crate::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<crate::tool_contracts::ToolExecutionResult, crate::parallel_execution::ToolRunError> {
        *self.seen.lock().unwrap() = self.latest.lock().unwrap().clone();
        Ok(crate::tool_contracts::ToolExecutionResult::success("deployed"))
    }

    fn format_error(
        &self,
        _tool_name: &trogonai_harness_types::ToolName,
        error: &crate::parallel_execution::ToolRunError,
    ) -> String {
        error.label().to_owned()
    }
}

#[test]
fn a_running_call_is_already_answered_as_possibly_executed_in_the_checkpoint_a_crash_leaves() {
    let rig = Rig::new();
    let config = a_config();
    let storage = StoredTurn::new(&rig, &config);
    let executor = ObservesCheckpoint {
        latest: storage.latest.clone(),
        seen: Mutex::new(None),
    };
    let call = ToolCall::local(
        trogonai_harness_types::ToolCallId::new("call-read").unwrap(),
        trogonai_harness_types::ToolName::new("read_file").unwrap(),
        "{}".to_owned(),
    );
    let provider = ScriptedRecovery::with(vec![
        vec![
            Ok(StreamEvent::Content("Running it.".into())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                tool_calls: vec![call.clone()],
                ..answering(Some("Running it."), FinishReason::ToolCalls)
            }))),
        ],
        terminal("done"),
    ]);

    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
        let tools = ToolDispatchSeams {
            executor: &executor,
            surfaces: crate::step_dispatch::SerialCallSurfaces {
                text: tools.surfaces.text,
                diffs: tools.surfaces.diffs,
                commands: tools.surfaces.commands,
                interactive: tools.surfaces.interactive,
                feedback: tools.surfaces.feedback,
                committed: tools.surfaces.committed,
                deferred: tools.surfaces.deferred,
                language: None,
            },
            ..*tools
        };
        run_recording_with_tools(&rig, &config, &a_named_job(), &provider, &storage, Some(&tools)).unwrap();
    });

    let left_behind = executor
        .seen
        .lock()
        .unwrap()
        .clone()
        .expect("a checkpoint was in force while the call ran");
    assert_eq!(
        left_behind.tool_state,
        trogonai_harness_session::RecoveryToolState::Uncertain
    );
    let step = left_behind
        .execution
        .tool_steps
        .iter()
        .find(|step| step.tool_calls.iter().any(|stored| stored.id == call.id))
        .expect("the checkpoint records the call that is running");
    assert_eq!(step.assistant.as_deref(), Some("Running it."));
    let answer = step.result_for(&call.id).expect("the call is answered");
    assert_eq!(answer.output, trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT);
    assert_eq!(answer.status, trogonai_harness_types::PersistedToolStatus::Failure);

    // The turn that did finish shows the model what the call returned, not the stand-in.
    let requests = provider.requests();
    let continuation: Vec<&str> = requests[1]
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(continuation, ["deployed"]);
    let state = futures_executor::block_on(storage.persisted());
    assert!(state.recovery_checkpoint.is_none());
    assert!(!format!("{:?}", state.history.turns()).contains(trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT));
}

/// A configured OpenAI Responses provider over `transport`, as a turn sees it.
fn configured_responses(transport: Arc<ScriptedTransport>, clock: &FixedClock) -> Arc<dyn StreamProvider> {
    let spec = trogonai_harness_gateway::ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "fixture".into(),
        base_url: "https://fixture.example/v1".into(),
        auth: trogonai_harness_gateway::ConfiguredAuth::Bearer,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiResponses { list_models: false },
        reviewer_model: None,
        binding_identity: [0; 32],
        model_metadata: vec![],
    };
    Arc::new(trogonai_harness_gateway::ConfiguredStreamProvider::new(
        trogonai_harness_gateway::bundle(&spec),
        transport,
        Some(Credential::new("secret").unwrap()),
        trogonai_harness_gateway::ConfiguredStreamTiming::new(Arc::new(clock.clone()), Arc::new(NeverFires)),
    ))
}

/// A route as the runtime configures it for a Responses provider, which never
/// asks for prompt caching; the test config's default route does. Keeps every
/// failure its streams ended with.
struct UncachedRoute {
    serving: Arc<dyn StreamProvider>,
    failures: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl StreamProvider for UncachedRoute {
    async fn stream(&self, mut request: ProviderRequest) -> Result<EventStream, ProviderError> {
        request.options.provider.prompt_caching = false;
        let failures = Arc::clone(&self.failures);
        let events = self.serving.stream(request).await?;
        Ok(Box::pin(futures_util::StreamExt::inspect(events, move |event| {
            if let Err(error) = event {
                failures.lock().unwrap().push(error.to_string());
            }
        })))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A timer whose waits never end, so no request deadline fires on its own.
struct NeverFires;

#[async_trait]
impl trogonai_harness_host::Timer for NeverFires {
    async fn sleep(&self, _: std::time::Duration) {
        futures_util::future::pending().await
    }
}

#[test]
fn a_responses_stream_cut_every_time_stops_at_the_attempt_limit_and_names_the_early_end() {
    const ATTEMPTS: u32 = 3;
    let rig = Rig::new();
    let mut config = a_config();
    config.gateway.max_provider_attempts = ATTEMPTS;
    let storage = StoredTurn::new(&rig, &config);
    // The stream opens and the connection closes cleanly, without a terminal event.
    let cut = b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_cut\",\"status\":\"in_progress\",\"output\":[]}}\n\n";
    let transport = Arc::new((0..ATTEMPTS).fold(ScriptedTransport::new(), |script, _| {
        script.answering(
            ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(cut),
        )
    }));

    let route = Arc::new(UncachedRoute {
        serving: configured_responses(Arc::clone(&transport), &rig.clock),
        failures: Arc::default(),
    });

    let _ = run_provider_controls(
        &rig,
        &config,
        &a_named_job(),
        Arc::clone(&route) as Arc<dyn StreamProvider>,
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: None,
            telemetry: None,
        },
    );

    assert_eq!(transport.sent().len(), ATTEMPTS as usize, "{}", rig.traced());
    transport.assert_consumed();
    assert!(
        !rig.ended().contains(&TurnPresentationOutcome::Completed),
        "{:?}",
        rig.ended()
    );
    let checkpoint = futures_executor::block_on(storage.persisted())
        .recovery_checkpoint
        .expect("a turn that ran out of attempts keeps where it stood");
    assert_eq!(checkpoint.attempts.remaining(), 0);
    // Each attempt, the last included, failed as a cut connection, not as a
    // bad answer.
    assert_eq!(
        *route.failures.lock().unwrap(),
        vec!["transport failure: responses stream ended before completion".to_owned(); ATTEMPTS as usize]
    );
}
