use super::loop_recovery_acceptance_tests::{
    RunControls, ScriptedRecovery, StoredTurn, run_recording_with_controls, run_recording_with_tools, terminal,
};
use super::*;
use std::cell::RefCell;

struct WarningSurface {
    session: RefCell<trogonai_harness_session::runtime::SessionRuntime>,
    cancel_during_capture: Option<CancelToken>,
}

impl WarningSurface {
    fn pending(cancel_during_capture: Option<CancelToken>) -> Self {
        let mut session = trogonai_harness_session::runtime::SessionRuntime::new(8);
        session.set_has_stale_shell_handles(true);
        Self {
            session: RefCell::new(session),
            cancel_during_capture,
        }
    }
}

#[async_trait(?Send)]
impl SurfaceContext for WarningSurface {
    fn return_unadmitted_context(&self, messages: &[Message]) {
        if messages.iter().any(|message| matches!(message, Message::ContextNote { note } if matches!(note.kind, trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles))) {
            self.session.borrow_mut().return_stale_shell_warning(true);
        }
    }

    async fn append_current(&self, messages: &mut Vec<Message>) {
        if self.session.borrow_mut().take_stale_shell_warning() {
            messages.push(Message::ContextNote {
                note: trogonai_harness_types::context_note::ContextNote {
                    kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                    sources: Vec::new(),
                    text: crate::runtime_context::STALE_SHELL_HANDLES_CONTEXT.into(),
                },
            });
        }
        if let Some(cancel) = &self.cancel_during_capture {
            cancel.cancel();
        }
    }
}

#[test]
fn failed_turn_admission_returns_only_its_newly_claimed_stale_warning() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let surface = WarningSurface::pending(None);
    let config = a_config();
    let mut job = a_job();
    job.images.push(trogonai_harness_types::chat::ImageAttachment {
        id: 0,
        path: "shot.png".into(),
        media_type: "image/png".into(),
        snapshot_path: None,
        snapshot_sha256: None,
    });
    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        checkpoints: None,
        failed_prompt_restorer: None,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
    };
    let opened = futures_executor::block_on(open_turn(seams, &config, &job, false));
    assert!(matches!(opened, Err(TurnExecutionError::Starting(_))));
    assert!(
        surface.session.borrow().has_stale_shell_handles(),
        "a failed admission consumed the warning"
    );
}

#[test]
fn cancellation_during_context_capture_returns_the_warning_before_execution() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let config = a_config();
    let surface = WarningSurface::pending(Some(config.cancel.clone()));
    let job = a_job();
    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        checkpoints: None,
        failed_prompt_restorer: None,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
    };
    let opened = futures_executor::block_on(open_turn(seams, &config, &job, false)).unwrap();
    assert!(matches!(opened, TurnOpened::Interrupted));
    assert!(
        surface.session.borrow().has_stale_shell_handles(),
        "cancelled capture consumed the warning"
    );
}

#[test]
fn failed_admission_does_not_reclaim_a_restored_stale_warning() {
    let closing = Closed::default();
    let clock = FixedClock::new();
    let tracer = Tracer::disabled();
    let view = HookRuntimeView::empty();
    let scope = Scope::interactive("/workspace");
    let screen = Screen::default();
    let catalog = Catalog::new();
    let surface = WarningSurface::pending(None);
    surface.session.borrow_mut().set_has_stale_shell_handles(false);
    let config = a_config();
    let mut job = a_job();
    job.turn_id = TurnId::new(1);
    resuming_with_a_saved_partial_reply(&mut job);
    job.recovery.as_mut().unwrap().checkpoint.execution.context_notes.push(
        trogonai_harness_types::context_note::PersistedContextNote {
            note: trogonai_harness_types::context_note::ContextNote {
                kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                sources: Vec::new(),
                text: "restored stale warning".into(),
            },
            after_tool_steps: 0,
        },
    );
    job.images.push(trogonai_harness_types::chat::ImageAttachment {
        id: 0,
        path: "shot.png".into(),
        media_type: "image/png".into(),
        snapshot_path: None,
        snapshot_sha256: None,
    });
    let seams = TurnExecutionSeams {
        opening: TurnOpeningRuntime {
            capabilities: &catalog,
            surface: &surface,
            tracer: &tracer,
        },
        cancel: &config.cancel,
        clock: &clock,
        closing: &closing,
        lifecycle: LifecycleContext::new(&view, &scope),
        statuses: &screen,
        checkpoints: None,
        failed_prompt_restorer: None,
        tracer: &tracer,
        context: TraceContext::default(),
        telemetry: None,
    };
    let opened = futures_executor::block_on(open_turn(seams, &config, &job, false));
    assert!(matches!(opened, Err(TurnExecutionError::Starting(_))));
    assert!(
        !surface.session.borrow().has_stale_shell_handles(),
        "restored warning was incorrectly claimed again"
    );
}

#[test]
fn host_managed_checkpoint_capture_does_not_claim_replayable_credential_authority() {
    let credential = TurnCredential {
        active: trogonai_harness_types::ProviderAuthorization::HostManaged,
        source: Some(trogonai_harness_types::CredentialSource::HostManaged),
        account_id: None,
        bound_host_provider: None,
        refresher: None,
    };
    let authority = credential.authority(trogonai_harness_types::ProviderId::Gateway, a_model());
    assert_eq!(authority.credential_source, None);
    assert_eq!(authority.credential_identity, None);
    assert_eq!(
        trogonai_harness_session::parse_turn_authority(&trogonai_harness_session::turn_authority_json(&authority))
            .unwrap(),
        authority
    );
    assert!(credential.active.is_host_managed());
}

#[test]
fn opening_cancellation_retires_the_saved_checkpoint_before_a_history_failure() {
    let rig = Rig::new();
    let config = a_config();
    let mut job = a_named_job();
    resuming_with_a_saved_partial_reply(&mut job);
    let storage = StoredTurn::new(&rig, &config);
    futures_executor::block_on(crate::runtime_deps::RecoveryCheckpointStore::set(
        &storage,
        job.recovery.as_ref().unwrap().checkpoint.clone(),
    ))
    .unwrap();
    storage.refuse_history.set(true);
    config.cancel.cancel();
    let result = futures_executor::block_on(open_turn(
        TurnExecutionSeams {
            opening: TurnOpeningRuntime {
                capabilities: &rig.catalog,
                surface: &rig.surface,
                tracer: &rig.tracer,
            },
            cancel: &config.cancel,
            clock: &rig.clock,
            closing: &storage,
            lifecycle: LifecycleContext::new(&rig.view, &rig.scope),
            statuses: &rig.screen,
            checkpoints: Some(&storage),
            failed_prompt_restorer: None,
            tracer: &rig.tracer,
            context: TraceContext::default(),
            telemetry: None,
        },
        &config,
        &job,
        false,
    ));
    assert!(result.is_err());
    let state = futures_executor::block_on(storage.persisted());
    let saved = state
        .recovery_checkpoint
        .expect("failed history keeps a durable terminal intent");
    assert_eq!(
        saved.disposition,
        trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
    );
    assert_eq!(saved.assistant_source.as_str(), Some("partial reply"));
}

struct CancelParent(CancelToken);
#[async_trait(?Send)]
impl ParentTurnContext for CancelParent {
    async fn prepare(&self) -> Option<PreparedParentTurnContext> {
        self.0.cancel();
        None
    }

    async fn acknowledge(&self, _: &[crate::runtime_deps::ParentTurnDeliveryAck]) {}
}
struct CancelAfterReply(CancelToken);
#[async_trait(?Send)]
impl crate::runtime_deps::UsageTally for CancelAfterReply {
    async fn report_usage(&self, _: crate::runtime_deps::ReportedUsage) {
        self.0.cancel();
    }
}

#[test]
fn step_opening_cancellation_keeps_terminal_intent_when_history_refuses() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let storage = StoredTurn::new(&rig, &config);
    storage.refuse_history.set(true);
    let provider = ScriptedRecovery::with(vec![terminal("must remain unused")]);
    let parent = CancelParent(config.cancel.clone());
    let result = run_recording_with_controls(
        &rig,
        &config,
        &job,
        &provider,
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: Some(&parent),
            usage: None,
            telemetry: None,
        },
    );
    assert!(result.is_err());
    assert_eq!(provider.request_count(), 0);
    let state = futures_executor::block_on(storage.persisted());
    assert_eq!(
        state
            .recovery_checkpoint
            .expect("failed history keeps terminal intent")
            .disposition,
        trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
    );
}

#[test]
fn cancellation_after_a_settled_reply_keeps_terminal_intent_on_history_failure() {
    let rig = Rig::new();
    let config = a_config();
    let job = a_named_job();
    let storage = StoredTurn::new(&rig, &config);
    storage.refuse_history.set(true);
    let provider = ScriptedRecovery::with(vec![terminal("actual completed provider reply")]);
    let usage = CancelAfterReply(config.cancel.clone());
    let result = run_recording_with_controls(
        &rig,
        &config,
        &job,
        &provider,
        &storage,
        None,
        RunControls {
            surface: &rig.surface,
            parent: None,
            usage: Some(&usage),
            telemetry: None,
        },
    );
    assert!(result.is_err());
    assert_eq!(provider.request_count(), 1);
    let state = futures_executor::block_on(storage.persisted());
    let saved = state.recovery_checkpoint.expect("failed history keeps terminal intent");
    assert_eq!(
        saved.disposition,
        trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
    );
    assert!(
        saved
            .assistant_source
            .as_str()
            .unwrap()
            .contains("actual completed provider reply")
    );
}

struct CancelDuringStop {
    name: trogonai_harness_contracts::HandlerName,
    cancel: CancelToken,
}

impl trogonai_harness_contracts::Hook for CancelDuringStop {
    fn name(&self) -> &trogonai_harness_contracts::HandlerName {
        &self.name
    }
}

#[async_trait]
impl trogonai_harness_contracts::StopHandler for CancelDuringStop {
    async fn run(
        &self,
        _: trogonai_harness_contracts::StopInput,
    ) -> Result<trogonai_harness_contracts::hook::StopAction, trogonai_harness_contracts::HandlerError> {
        self.cancel.cancel();
        Err(trogonai_harness_contracts::HandlerError::Cancelled)
    }
}

struct CancelDuringTool(CancelToken);

#[async_trait(?Send)]
impl crate::runtime_deps::ToolExecutor for CancelDuringTool {
    async fn execute(
        &self,
        request: crate::tool_contracts::ToolExecutionRequest<'_>,
    ) -> Result<crate::tool_contracts::ToolExecutionResult, crate::parallel_execution::ToolRunError> {
        if request.call.id.as_str() == "cancel-tool" {
            self.0.cancel();
        }
        Ok(crate::tool_contracts::ToolExecutionResult::success(
            "confirmed tool evidence",
        ))
    }

    fn format_error(
        &self,
        _: &trogonai_harness_types::ToolName,
        error: &crate::parallel_execution::ToolRunError,
    ) -> String {
        error.label().to_owned()
    }
}

fn terminal_cancellation_keeps_intent(stop_hook: bool, refuse_history: bool) {
    let config = a_config();
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    if stop_hook {
        hooks
            .register_stop(Arc::new(CancelDuringStop {
                name: trogonai_harness_contracts::HandlerName::new("cancel-stop").unwrap(),
                cancel: config.cancel.clone(),
            }))
            .unwrap();
    }
    let rig = Rig::hooked(hooks.freeze());
    let job = a_named_job();
    let storage = StoredTurn::new(&rig, &config);
    storage.refuse_history.set(refuse_history);
    let retained = "completed reply before terminal cancellation";
    let events = if stop_hook {
        terminal(retained)
    } else {
        vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: Some(retained.into()),
            tool_calls: vec![crate::tool_batch::tests::call("cancel-tool", "read_file")],
            ..answering(None, FinishReason::ToolCalls)
        })))]
    };
    let provider = ScriptedRecovery::with(vec![
        vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("completed-tool", "read_file")],
            ..answering(None, FinishReason::ToolCalls)
        })))],
        events,
    ]);
    let executor = CancelDuringTool(config.cancel.clone());
    let result = crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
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
        run_recording_with_tools(&rig, &config, &job, &provider, &storage, Some(&tools))
    });
    assert_eq!(provider.request_count(), 2);
    assert!(config.cancel.is_cancelled(), "the production cancellation branch ran");
    assert_eq!(result.is_err(), refuse_history, "{result:?}");
    let state = futures_executor::block_on(storage.persisted());
    if !refuse_history {
        assert!(state.recovery_checkpoint.is_none(), "successful history clears intent");
        return;
    }
    let saved = state
        .recovery_checkpoint
        .expect("failed history retains terminal intent");
    assert_eq!(
        saved.disposition,
        trogonai_harness_session::RecoveryCheckpointDisposition::HistoryOnly
    );
    assert!(saved.assistant_source.as_str().unwrap().contains(retained));
    assert!(
        saved
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .any(|result| result.call.as_str() == "completed-tool")
    );
    assert_eq!(saved.authority.provider, job.provider);
    assert_eq!(saved.authority.model, job.route.model);
    let resumed_config = a_config();
    let mut resumed_job = a_named_job();
    resumed_job.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: saved,
        source_already_presented: false,
    });
    let unused = ScriptedRecovery::with(vec![terminal("must not run")]);
    let reopened = StoredTurn::new(&rig, &resumed_config);
    let resumed = run_recording_with_tools(&rig, &resumed_config, &resumed_job, &unused, &reopened, None);
    assert!(resumed.is_err());
    assert_eq!(unused.request_count(), 0, "reopened terminal intent refuses execution");
}

#[test]
fn tool_dispatch_cancellation_keeps_terminal_intent_when_history_refuses() {
    terminal_cancellation_keeps_intent(false, true);
}

#[test]
fn stop_hook_cancellation_keeps_terminal_intent_when_history_refuses() {
    terminal_cancellation_keeps_intent(true, true);
}

#[test]
fn tool_dispatch_cancellation_clears_intent_after_history_succeeds() {
    terminal_cancellation_keeps_intent(false, false);
}

#[test]
fn stop_hook_cancellation_clears_intent_after_history_succeeds() {
    terminal_cancellation_keeps_intent(true, false);
}
