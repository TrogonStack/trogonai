//! Unit tests for run cancellation acceptance.

use super::*;
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};
use trogonai_harness_agent::attempt_outcome::{RecoveredFailure, RecoveredSeams, settle_recovered_attempt};
use trogonai_harness_agent::checkpoint::RecoveryRoute;
use trogonai_harness_agent::finalization::{PromptFinishTrace, TurnClosing, TurnClosingError, TurnFinalizationGuard};
use trogonai_harness_agent::interruption::InterruptionRecord;
use trogonai_harness_agent::loop_state::{AbandonedToolStart, CommonStopState, TurnRecoveryPlan};
use trogonai_harness_agent::recovery::{FailureCause, ToolEvidence};
use trogonai_harness_agent::route_recovery_line::RouteRecoveryLine;
use trogonai_harness_agent::runtime_deps::PendingAnswer;
use trogonai_harness_agent::tool_batch::OutputPreparation;
use trogonai_harness_agent::tool_presentation::{ProvisionalToolStatuses, StatusRowContext};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_interaction::app_session_runtime::{HistoryAppendMode, HistoryAppendOutcome, Persistence};
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{Disposition, Message, ToolCall, ToolCallId, ToolName, TurnPresentationOutcome};

#[derive(Default)]
struct HeldAnswer(ProvisionalToolStatuses);

#[async_trait(?Send)]
impl PendingAnswer for HeldAnswer {
    async fn flush(&mut self) {}
    fn rows(&mut self) -> &mut ProvisionalToolStatuses {
        &mut self.0
    }
}

struct InterruptBackoff(CancelToken);

#[async_trait]
impl Timer for InterruptBackoff {
    async fn sleep(&self, _duration: std::time::Duration) {
        self.0.cancel();
    }
}

#[derive(Clone, Copy)]
enum Publication {
    Keep,
    BlockResults,
    UncertainSync,
    Deferred,
}

struct FaultedNativeClosing<'a, 'ctx> {
    context: &'a AskContext<'ctx, trogonai_harness_host::memory::OfflineTransport>,
    sessions: Arc<MemoryPrivateDir>,
    fault_reached: Arc<AtomicBool>,
    publication: Publication,
}

#[async_trait(?Send)]
impl TurnClosing for FaultedNativeClosing<'_, '_> {
    async fn finalize_turn(
        &self,
        turn: trogonai_harness_types::TurnId,
        outcome: TurnPresentationOutcome,
        disposition: Option<Disposition>,
    ) -> Result<(), TurnClosingError> {
        TurnClosing::finalize_turn(self.context, turn, outcome, disposition).await
    }

    async fn propagate_history_turn(&self, mut turn: HistoryTurn) -> Result<(), TurnClosingError> {
        self.fault_reached.store(true, Ordering::SeqCst);
        if matches!(self.publication, Publication::BlockResults) {
            let directory = self.sessions.dir(cancellation_session_id().as_str()).unwrap();
            assert!(
                !directory.names().iter().any(|name| name == "tool-results"),
                "the blocked artifact namespace was unused before terminal publication"
            );
            directory.put_file(
                "tool-results",
                b"unavailable artifact directory".to_vec(),
                trogonai_harness_host::Mode::PRIVATE_FILE,
            );
        }
        if matches!(self.publication, Publication::UncertainSync) {
            self.context
                .with_writable_session(|mut writable| {
                    let turn = &mut turn;
                    async move {
                        let result = writable.prepare_history_turn_for_commit(turn).await;
                        (writable, result)
                    }
                })
                .await
                .map_err(|error| TurnClosingError::new(error.to_string()))?;
            self.sessions.faults().fail_file_sync();
        }
        self.context.propagate_history_turn(turn).await
    }

    async fn publish_finished_prompt(&self, finished: FinishedPrompt) -> Result<(), TurnClosingError> {
        TurnClosing::publish_finished_prompt(self.context, finished).await
    }
}

fn completed_checkpoint() -> RecoveryCheckpoint {
    let mut checkpoint = recovery_checkpoint_with("keep the completed read", Vec::new());
    let call = ToolCall::local(
        ToolCallId::new("completed-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"note.txt"}"#.to_owned(),
    );
    checkpoint
        .execution
        .tool_steps
        .push(trogonai_harness_types::ToolExecutionStep::new(
            vec![call.clone()],
            vec![trogonai_harness_types::PersistedToolResult::new(
                call.id,
                call.name,
                trogonai_harness_types::PersistedToolStatus::Success,
                "already completed evidence",
            )],
        ));
    checkpoint
}

fn failing_cancellation(
    sessions: Arc<MemoryPrivateDir>,
    fault_reached: Arc<AtomicBool>,
    publication: Publication,
) -> ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> {
    Rc::new(move |ctx, _semantic, lifecycle, _config, job| {
        let sessions = Arc::clone(&sessions);
        let fault_reached = Arc::clone(&fault_reached);
        Box::pin(async move {
            let closing = FaultedNativeClosing {
                context: ctx,
                sessions,
                fault_reached,
                publication,
            };
            let mut finalization = TurnFinalizationGuard::new(
                if matches!(publication, Publication::Deferred) {
                    ctx
                } else {
                    &closing
                },
                &ctx.tracer,
                job.turn_id,
                lifecycle,
            );
            let mut finish_trace = PromptFinishTrace::new(&ctx.tracer, TraceContext::default());
            let mut messages = Vec::<Message>::new();
            let checkpoint = &job.recovery.as_ref().expect("a resumed turn").checkpoint;
            trogonai_harness_session::history_messages::append_execution_memory_messages(
                &mut messages,
                &checkpoint.execution,
            );
            let completed_names = vec![ToolName::new("read_file").unwrap()];
            let mut answer = HeldAnswer::default();
            let mut line = RouteRecoveryLine::new();
            let mut record = InterruptionRecord::new();
            let mut stop_state = CommonStopState::default();
            let mut plan = TurnRecoveryPlan::fresh(false, 4);
            let mut abandoned = AbandonedToolStart::default();
            let mut route = RecoveryRoute::new(job.route.model.clone(), false, false);
            let markers = trogonai_harness_agent::runtime_deps::DiffMarkerStyles::default();
            let rows = StatusRowContext {
                sink: ctx,
                describer: ctx,
                registry: ctx.tool_registry(),
                turn: job.turn_id,
                advertised_dynamic_tool_names: &[],
                diff_markers: &markers,
                subagent_status_renderer: None,
            };
            let user = job.user_turn();
            let timer = InterruptBackoff(ctx.cancel.clone());
            settle_recovered_attempt(
                RecoveredSeams {
                    checkpoints: Some(ctx),
                    failed_prompt_restorer: None,
                    job: &job,
                    origin: trogonai_harness_permissions::classification::ReviewOrigin::Root,
                    clock: ctx.clock.as_ref(),
                    timer: &timer,
                    tracer: &ctx.tracer,
                    context: TraceContext::default(),
                    cancel: &ctx.cancel,
                    answer: &mut answer,
                    recovery_line: &mut line,
                    statuses: ctx,
                    row_context: &rows,
                    preparation: OutputPreparation {
                        store_available: false,
                        limit: trogonai_harness_tooling::OutputLimit::default(),
                    },
                    finalization: &mut finalization,
                    finish_trace: &mut finish_trace,
                    record: &mut record,
                    stop_state: &mut stop_state,
                    plan: &mut plan,
                    abandoned: &mut abandoned,
                    route: &mut route,
                },
                RecoveredFailure {
                    cause: FailureCause::ProviderUnavailable,
                    diagnostic: trogonai_harness_types::ModelFailureDiagnostic::new("provider unavailable"),
                    tool: ToolEvidence::None,
                    retry_after: None,
                    replay_safe: true,
                    assistant_source: "read finished before cancellation",
                    tool_calls: &[],
                    answered: None,
                    selected_model: &job.route.model,
                    turn_id: std::num::NonZeroU64::new(job.turn_id.get()).unwrap(),
                    user: &user,
                    current_turn_messages: &messages,
                    completed_tool_names: &completed_names,
                },
            )
            .await
            .map_err(|error| ProcessQueuedPromptError {
                message: error.to_string(),
            })?;
            Ok(())
        })
    })
}

#[derive(Debug)]
struct Preferences;

#[async_trait]
impl trogonai_harness_session::migration::MigrationSettings for Preferences {
    async fn for_workspace(
        &self,
        _root: &trogonai_harness_session::layout::WorkspaceRoot,
    ) -> trogonai_harness_session::DurableSessionPreferences {
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").unwrap())
    }
}

struct NoImages;
#[async_trait(?Send)]
impl trogonai_harness_session::resume::LegacyImageRepair for NoImages {
    async fn capture(
        &self,
        _dir: &std::path::Path,
        _image: &ImageAttachment,
    ) -> Result<ImageAttachment, trogonai_harness_images::SnapshotUnavailableError> {
        unreachable!("the cancelled turn has no images")
    }
    async fn discard(&self, _path: &str) {}
}

fn cancellation_session_id() -> trogonai_harness_types::SessionId {
    trogonai_harness_types::SessionId::new("01ARZ3NDEKTSV4RRFFQ69G5FAA").unwrap()
}

fn session_store(
    sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    mode: trogonai_harness_session::log_markers::OpenMode,
) -> trogonai_harness_session::store::SessionStore {
    trogonai_harness_session::store::SessionStore::new(
        trogonai_harness_session::root::SessionsRoot::over(
            trogonai_harness_host::private_state::PrivateStore::new(sessions),
            "/home/ada",
            mode,
        ),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").unwrap(),
        Arc::new(Preferences),
    )
}

fn initial_stores(
    sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
) -> InitializeSessionStoresFn<trogonai_harness_host::memory::OfflineTransport> {
    Rc::new(move |ctx| {
        let sessions = Arc::clone(&sessions);
        Box::pin(async move {
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let state = trogonai_harness_session::DurableSessionState::new(
                cancellation_session_id(),
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").unwrap(),
                trogonai_harness_types::UnixMillis::from_system_time(ctx.clock.now()).unwrap(),
                trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").unwrap()),
            );
            let mut writable = root
                .start_conversation_session(state, &ctx.log_options, &ctx.session_host())
                .await
                .map_err(|error| InitializeSessionStoresError {
                    message: error.to_string(),
                })?;
            trogonai_harness_session::start::attach_loaded_writable_child_capability(
                root.display_root(),
                &mut writable,
            )
            .await
            .map_err(|error| InitializeSessionStoresError {
                message: error.to_string(),
            })?;
            *ctx.writable.lock().unwrap() = Some(NativeWritableSession::from_conversation(writable));
            ctx.set_recovery_checkpoint(completed_checkpoint())
                .await
                .map_err(|error| InitializeSessionStoresError {
                    message: error.to_string(),
                })?;
            Ok(())
        })
    })
}

fn restored_state(
    sessions: &Arc<dyn trogonai_harness_host::PrivateDirHandle>,
) -> trogonai_harness_session::DurableSessionState {
    let store = session_store(
        Arc::clone(sessions),
        trogonai_harness_session::log_markers::OpenMode::ReadOnly,
    );
    let clock: Arc<dyn Clock> = Arc::new(trogonai_harness_host::memory::FixedClock::new());
    let timer = trogonai_harness_host::memory::FixedTimer::default();
    struct Bytes;
    impl Entropy for Bytes {
        fn fill(&self, bytes: &mut [u8]) {
            bytes.fill(3);
        }
    }
    let cancel = CancelToken::new();
    let tracer = Arc::new(trogonai_harness_host::Tracer::disabled());
    futures_executor::block_on(store.load_read_only(
        &cancellation_session_id(),
        &trogonai_harness_session::store_types::ResumeOptions::default(),
        &trogonai_harness_session::writable::SessionHost {
            clock: &clock,
            timer: &timer,
            entropy: &Bytes,
            cancel: &cancel,
            tracer: &tracer,
        },
    ))
    .unwrap()
}

fn reopening_stores(
    sessions: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
) -> InitializeSessionStoresFn<trogonai_harness_host::memory::OfflineTransport> {
    Rc::new(move |ctx| {
        let sessions = Arc::clone(&sessions);
        Box::pin(async move {
            let root = trogonai_harness_session::root::SessionsRoot::over(
                trogonai_harness_host::private_state::PrivateStore::new(sessions),
                "/home/ada",
                trogonai_harness_session::log_markers::OpenMode::Writable,
            );
            let store = trogonai_harness_session::store::SessionStore::new(
                root,
                trogonai_harness_session::layout::WorkspaceRoot::new("/w").unwrap(),
                Arc::new(Preferences),
            );
            let wait = trogonai_harness_session::latest_publish::HeldCommitWait {
                within: std::time::Duration::from_secs(1),
                clock: Arc::clone(&ctx.clock),
                timer: Arc::clone(&ctx.timer),
                cancel: ctx.cancel.clone(),
            };
            let writable = store
                .resume_for_write(
                    &cancellation_session_id(),
                    &trogonai_harness_session::store_types::ResumeOptions::default(),
                    &NoImages,
                    &wait,
                    &ctx.session_host(),
                )
                .await
                .map_err(|error| InitializeSessionStoresError {
                    message: error.to_string(),
                })?;
            *ctx.writable.lock().unwrap() = Some(NativeWritableSession::from_conversation(writable));
            Ok(())
        })
    })
}

#[derive(Clone, Copy)]
enum DeferredPublication {
    Queued,
    Commit,
    Refuse,
}

fn check_deferred_native_cancellation(publication: DeferredPublication) {
    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions.clone();
    let parked = Arc::new(Mutex::new(None::<FinishedPrompt>));
    let settled = Arc::new(AtomicBool::new(false));
    let base = failing_cancellation(
        sessions.clone(),
        Arc::new(AtomicBool::new(false)),
        Publication::Deferred,
    );
    let pending = Arc::clone(&parked);
    let reached = Arc::clone(&settled);
    let durable = sessions.clone();
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |ctx, semantic, lifecycle, config, job| {
            let finish = base(ctx, semantic, lifecycle, config, job);
            let pending = Arc::clone(&pending);
            let reached = Arc::clone(&reached);
            let durable = durable.clone();
            Box::pin(async move {
                finish.await?;
                assert!(pending.lock().unwrap().is_some());
                let directory = durable.dir(cancellation_session_id().as_str()).unwrap();
                let sidecar: serde_json::Value = serde_json::from_slice(
                    &directory
                        .read(trogonai_harness_session::session_metadata::RECOVERY_CHECKPOINT_FILE)
                        .expect("queued native cancellation retains its durable recovery sidecar"),
                )
                .unwrap();
                let checkpoint =
                    trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&sidecar["checkpoint"])
                        .expect("queued native cancellation retains durable terminal intent");
                assert_eq!(checkpoint.disposition, RecoveryCheckpointDisposition::HistoryOnly);
                assert_eq!(checkpoint.turn_id.get(), 7);
                assert_eq!(
                    checkpoint.execution.tool_steps[0].tool_results[0].output,
                    "already completed evidence"
                );
                assert!(
                    ctx.writable
                        .lock()
                        .unwrap()
                        .as_ref()
                        .unwrap()
                        .state()
                        .history
                        .turns()
                        .is_empty()
                );
                reached.store(true, Ordering::SeqCst);
                if matches!(publication, DeferredPublication::Queued) {
                    assert!(pending.lock().unwrap().is_some());
                    return Ok(());
                }
                if matches!(publication, DeferredPublication::Refuse) {
                    directory.put_file(
                        "tool-results",
                        b"blocked artifact namespace".to_vec(),
                        trogonai_harness_host::Mode::PRIVATE_FILE,
                    );
                }
                let finished = pending.lock().unwrap().take().unwrap();
                let mut persistence = Persistence::default();
                persistence.replace_writable(ctx.writable.lock().unwrap().take());
                let settlement = CancelToken::new();
                let host = trogonai_harness_session::writable::SessionHost {
                    clock: &ctx.clock,
                    timer: ctx.timer.as_ref(),
                    entropy: ctx.entropy.as_ref(),
                    cancel: &settlement,
                    tracer: &ctx.tracer,
                };
                let mut session = std::mem::replace(
                    &mut *ctx.session.lock().unwrap(),
                    SessionRuntime::new(ctx.cfg.max_history_turns),
                );
                let result = persistence
                    .append_finished_prompt(
                        &mut session,
                        &finished,
                        0,
                        0,
                        None,
                        trogonai_harness_types::UnixMillis::from_system_time(ctx.clock.now()).unwrap(),
                        HistoryAppendMode::FinishedPrompt,
                        &ctx.log_options,
                        &host,
                    )
                    .await
                    .unwrap();
                *ctx.session.lock().unwrap() = session;
                let state = persistence.writable().unwrap().state();
                match publication {
                    DeferredPublication::Commit => {
                        assert_eq!(result, HistoryAppendOutcome::Committed);
                        assert_eq!(ctx.session.lock().unwrap().history().len(), 1);
                        assert!(state.recovery_checkpoint.is_none());
                    }
                    DeferredPublication::Refuse => {
                        assert!(matches!(
                            result,
                            HistoryAppendOutcome::CommittedWithPersistenceFailure(_)
                        ));
                        assert!(state.history.turns().is_empty());
                        assert_eq!(
                            state.recovery_checkpoint.as_ref().unwrap().disposition,
                            RecoveryCheckpointDisposition::HistoryOnly
                        );
                    }
                    DeferredPublication::Queued => unreachable!(),
                }
                *ctx.writable.lock().unwrap() = persistence.replace_writable(None);
                Ok(())
            })
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let initialize = initial_stores(Arc::clone(&view));
    deps.initialize_session_stores = Rc::new(move |ctx| {
        let initialize = Rc::clone(&initialize);
        let parked = Arc::clone(&parked);
        Box::pin(async move {
            initialize(ctx).await?;
            ctx.publish_finished_prompt = Some(Arc::new(move |finished| {
                assert!(parked.lock().unwrap().replace(finished).is_none());
                Ok(())
            }));
            Ok(())
        })
    });
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    )
    .unwrap();
    assert!(settled.load(Ordering::SeqCst));
    let restored = restored_state(&view);
    match publication {
        DeferredPublication::Commit => {
            assert_eq!(restored.history.turns().len(), 1);
            assert!(restored.recovery_checkpoint.is_none());
        }
        DeferredPublication::Queued | DeferredPublication::Refuse => {
            assert!(restored.history.turns().is_empty());
            assert_eq!(
                restored.recovery_checkpoint.as_ref().unwrap().disposition,
                RecoveryCheckpointDisposition::HistoryOnly
            );
        }
    }
}

#[test]
fn deferred_native_cancellation_keeps_intent_until_durable_history_commits() {
    check_deferred_native_cancellation(DeferredPublication::Commit);
}

#[test]
fn deferred_native_cancellation_keeps_intent_while_finished_delivery_is_queued() {
    check_deferred_native_cancellation(DeferredPublication::Queued);
}

#[test]
fn deferred_native_cancellation_keeps_intent_when_durable_history_refuses() {
    check_deferred_native_cancellation(DeferredPublication::Refuse);
}

#[test]
fn failed_native_cancel_publication_cannot_readmit_the_completed_turn_after_reopen() {
    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let fault_reached = Arc::new(AtomicBool::new(false));
    let base = failing_cancellation(
        Arc::clone(&sessions),
        Arc::clone(&fault_reached),
        Publication::BlockResults,
    );
    let before_cancel = Arc::new(Mutex::new(None::<Vec<u8>>));
    let captured = Arc::clone(&before_cancel);
    let durable = Arc::clone(&sessions);
    let process: ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        Rc::new(move |ctx, semantic, lifecycle, config, job| {
            let finish = base(ctx, semantic, lifecycle, config, job);
            let captured = Arc::clone(&captured);
            let durable = Arc::clone(&durable);
            Box::pin(async move {
                let directory = durable.dir(cancellation_session_id().as_str()).unwrap();
                let before = directory
                    .read(trogonai_harness_session::log_markers::EVENTS_FILE)
                    .unwrap();
                assert!(!before.is_empty(), "canonical startup journal is present");
                let text = std::str::from_utf8(&before).expect("startup journal is UTF-8");
                for (sequence, line) in (1_u64..).zip(text.split_inclusive('\n')) {
                    let frame = trogonai_harness_session::conversation_frame::decode_conversation_frame(line)
                        .expect("every startup record is a valid public conversation frame");
                    assert_eq!(frame.seq, sequence, "startup sequence is contiguous");
                    assert_eq!(
                        frame.event,
                        trogonai_harness_session::conversation_frame::ConversationEventKind::ComponentPublication,
                        "pre-cancellation journal must contain no terminal or history frame"
                    );
                }
                assert!(captured.lock().unwrap().replace(before).is_none());
                finish.await
            })
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let session_view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions.clone();
    deps.initialize_session_stores = initial_stores(Arc::clone(&session_view));
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    let first = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    assert!(
        fault_reached.load(Ordering::SeqCst),
        "actual native history publication reached"
    );
    assert!(first.is_err(), "the storage refusal must be reported");
    let directory = sessions.dir(cancellation_session_id().as_str()).unwrap();
    let bound: serde_json::Value = serde_json::from_slice(
        &directory
            .read(trogonai_harness_session::session_metadata::RECOVERY_CHECKPOINT_FILE)
            .unwrap(),
    )
    .unwrap();
    let retired =
        trogonai_harness_session::durable_state_codec::parse_recovery_checkpoint(&bound["checkpoint"]).unwrap();
    assert_eq!(retired.disposition, RecoveryCheckpointDisposition::HistoryOnly);
    assert_eq!(retired.turn_id.get(), 7);
    assert_eq!(
        retired.execution.tool_steps[0].tool_results[0].call.as_str(),
        "completed-read"
    );
    assert_eq!(
        retired.execution.tool_steps[0].tool_results[0].output,
        "already completed evidence"
    );
    futures_executor::block_on(trogonai_harness_host::PrivateDirHandle::remove_child(
        directory.as_ref(),
        &trogonai_harness_host::private_state::LeafName::new("tool-results").unwrap(),
    ))
    .unwrap();

    assert!(
        directory
            .read(trogonai_harness_session::log_markers::EVENTS_FILE)
            .unwrap()
            .as_slice()
            == before_cancel
                .lock()
                .unwrap()
                .as_ref()
                .expect("pre-cancellation journal captured")
                .as_slice(),
        "preparation failure must preserve every pre-cancellation journal byte and append no terminal frame"
    );
    let restored = restored_state(&session_view);

    assert!(
        restored
            .recovery_checkpoint
            .as_ref()
            .is_none_or(|checkpoint| checkpoint.disposition == RecoveryCheckpointDisposition::HistoryOnly),
        "a cancelled turn must never reopen as continuable: {:?}",
        restored.recovery_checkpoint
    );
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = reopening_stores(session_view);
    let next = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    let Err(error) = next else {
        panic!("the cancelled turn cannot be admitted again")
    };
    assert_eq!(error.to_string(), "NoPendingRecovery");
    assert!(
        seen.borrow().is_none(),
        "no cancelled provider/tool execution is queued"
    );
}
#[test]
fn a_committed_native_cancellation_reopens_as_one_terminal_turn() {
    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let reached = Arc::new(AtomicBool::new(false));
    let process = failing_cancellation(Arc::clone(&sessions), Arc::clone(&reached), Publication::Keep);
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let trace = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    deps.tracer = Arc::new(
        trogonai_harness_host::Tracer::disabled()
            .with_scopes(trogonai_harness_host::trace::ScopeFilter::configured(Some("session")))
            .with_sink(trace.clone()),
    );
    let session_view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions.clone();
    deps.initialize_session_stores = initial_stores(Arc::clone(&session_view));
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    )
    .unwrap_or_else(|error| panic!("{error}; trace: {}", trace.written()));
    assert!(reached.load(Ordering::SeqCst));
    let state = restored_state(&session_view);
    assert!(state.recovery_checkpoint.is_none());
    assert_eq!(state.history.turns().len(), 1);
    let HistoryTurn::Interrupted(turn) = &state.history.turns()[0] else {
        panic!("cancelled turn")
    };
    assert_eq!(
        turn.terminal_reason,
        trogonai_harness_types::InterruptedTerminalReason::Cancelled
    );
    assert_eq!(
        turn.execution.tool_steps[0].tool_results[0].output,
        "already completed evidence"
    );
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = reopening_stores(session_view);
    let next = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    let Err(error) = next else {
        panic!("a cancelled turn must not be admitted")
    };
    assert_eq!(error.to_string(), "NoPendingRecovery");
    assert!(seen.borrow().is_none());
}
#[test]
fn native_continue_recovery_never_queues_a_history_only_checkpoint() {
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let mut checkpoint = completed_checkpoint();
    checkpoint.disposition = RecoveryCheckpointDisposition::HistoryOnly;
    deps.initialize_session_stores = test_session_stores_holding(Some(checkpoint));
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    let result = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    assert!(seen.borrow().is_none(), "history-only turn7 was queued again");
    assert!(result.is_err(), "history-only recovery must be refused");
}
#[test]
fn uncertain_native_cancellation_append_reopens_without_a_second_terminal_turn() {
    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let reached = Arc::new(AtomicBool::new(false));
    let process = failing_cancellation(Arc::clone(&sessions), Arc::clone(&reached), Publication::UncertainSync);
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    let view: Arc<dyn trogonai_harness_host::PrivateDirHandle> = sessions.clone();
    deps.initialize_session_stores = initial_stores(Arc::clone(&view));
    let config = crate::ask::test_fixtures::TestAskConfigDeps::new();
    let resolver = config.credential_resolver();
    let first = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    assert!(reached.load(Ordering::SeqCst));
    assert!(first.is_err(), "failed terminal sync must be reported");
    sessions.faults().heal();
    let directory = sessions.dir(cancellation_session_id().as_str()).unwrap();
    let raw = String::from_utf8(
        directory
            .read(trogonai_harness_session::log_markers::EVENTS_FILE)
            .unwrap(),
    )
    .unwrap();
    let endings = raw
        .split_inclusive('\n')
        .map(|line| trogonai_harness_session::conversation_event::decode_conversation_envelope(line).unwrap())
        .filter(|frame| {
            matches!(
                frame.event,
                trogonai_harness_session::conversation_event::ConversationEvent::Interrupted(_)
            )
        })
        .count();
    assert!(endings <= 1, "an uncertain terminal append cannot duplicate its ending");
    let restored = restored_state(&view);
    match restored.history.turns() {
        [HistoryTurn::Interrupted(turn)] => {
            assert_eq!(
                turn.terminal_reason,
                trogonai_harness_types::InterruptedTerminalReason::Cancelled
            );
            assert_eq!(
                turn.execution.tool_steps[0].tool_results[0].call.as_str(),
                "completed-read"
            );
            assert!(restored.recovery_checkpoint.is_none());
        }
        [] => {
            let retired = restored
                .recovery_checkpoint
                .as_ref()
                .expect("the terminal intent survives rollback");
            assert_eq!(retired.disposition, RecoveryCheckpointDisposition::HistoryOnly);
            assert_eq!(retired.turn_id.get(), 7);
            assert_eq!(
                retired.execution.tool_steps[0].tool_results[0].call.as_str(),
                "completed-read"
            );
        }
        _ => panic!("an uncertain append cannot duplicate or replace the terminal turn"),
    }
    let (process, seen) = recording_process_queued_prompt();
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_with_process(process);
    deps.initialize_session_stores = reopening_stores(view);
    let next = run_prompt_internal(
        "",
        None,
        config.config(&resolver),
        run_options_for(deps, true, true),
        None,
    );
    let Err(error) = next else {
        panic!("uncertain terminal publication cannot be replayed")
    };
    assert_eq!(error.to_string(), "NoPendingRecovery");
    assert!(seen.borrow().is_none());
}
