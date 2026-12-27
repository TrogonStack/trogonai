//! Unit tests for the `ask::agent_deps` module.

use futures_executor::block_on;
use trogonai_harness_agent::parallel_execution::InnerToolUsageSink;
use trogonai_harness_contracts::mutation::MutationOperation;
use trogonai_harness_text::diff::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_tooling::mutation_apply::ChangeTrackerHandoff;
use trogonai_harness_types::lifecycle_id::TurnId;
use trogonai_harness_types::{ToolCallId, UnixMillis};

use super::*;
use crate::ask::test_fixtures::{ScriptedAskConfigDeps, SharedScriptedTransport, test_prompt_run_deps_scripted};
use crate::ask::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process};
use futures_util::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use trogonai_harness_agent::attempt_loop::TurnProviders;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};

fn a_committed_write() -> CommittedFileHandoff {
    let preview = FileChangePreview::new(
        PreviewPath::new("src/main.rs".to_owned(), 4, false).expect("a path with a basename"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "fn main() {}".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("rows that agree with the summary");
    CommittedFileHandoff::new(
        preview,
        ChangeTrackerHandoff {
            operation: MutationOperation::Write,
            raw_path: "src/main.rs".to_owned(),
            previous_content: None,
            committed_content: trogonai_harness_types::ContentHash::of(b"fn main() {}\n"),
            committed_at: UnixMillis::new(1_700_000_000_000),
        },
    )
}

fn a_call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("valid call id"),
        ToolName::new(name).expect("valid tool name"),
        arguments_json.to_string(),
    )
}

fn with_ask_context<Out>(
    body: impl FnOnce(&mut crate::ask::run::AskContext<'_, trogonai_harness_host::memory::OfflineTransport>) -> Out,
) -> Out {
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: crate::ask::run::ProcessQueuedPromptFn<trogonai_harness_host::memory::OfflineTransport> =
        std::rc::Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<(), crate::ask::run::ProcessQueuedPromptError>>>,
                >
        });
    let deps = test_prompt_run_deps_with_process(process);
    let mut ctx = crate::ask::run::AskContext::new(cfg, deps, std::path::PathBuf::from("/w"));
    body(&mut ctx)
}

#[test]
fn no_save_reply_reports_retain_nullable_counts_once_and_reject_conflicts() {
    with_ask_context(|ctx| {
        let position = trogonai_harness_agent::runtime_deps::ReplyUsagePosition {
            turn: TurnId::new(11),
            step: trogonai_harness_types::lifecycle_id::StepId::new(2),
            reply: std::num::NonZeroU64::MIN,
        };
        let usage = trogonai_harness_types::ProviderUsage {
            input_tokens: Some(9),
            output_tokens: Some(0),
            cache_read_tokens: Some(0),
            cache_write_tokens: None,
            reasoning_tokens: Some(0),
            charged_micros: None,
        };
        assert!(ctx.writable.lock().unwrap().is_none());
        block_on(ctx.report_reply_usage(position, usage)).unwrap();
        block_on(ctx.report_reply_usage(position, usage)).unwrap();
        assert_eq!(ctx.turn_usage.get(), usage);
        assert_eq!(ctx.reply_usage_receipts.borrow().len(), 1);
        let changed = trogonai_harness_types::ProviderUsage {
            input_tokens: Some(10),
            ..usage
        };
        assert!(matches!(
            block_on(ctx.report_reply_usage(position, changed)),
            Err(trogonai_harness_agent::runtime_deps::UsagePersistenceError::Conflict)
        ));
        assert_eq!(ctx.turn_usage.get(), usage);
        let next_reply = trogonai_harness_agent::runtime_deps::ReplyUsagePosition {
            reply: std::num::NonZeroU64::new(2).unwrap(),
            ..position
        };
        block_on(ctx.report_reply_usage(next_reply, changed)).unwrap();
        block_on(ctx.report_reply_usage(next_reply, changed)).unwrap();
        assert_eq!(ctx.turn_usage.get().input_tokens, Some(19));
        assert_eq!(ctx.turn_usage.get().cache_read_tokens, Some(0));
        assert_eq!(ctx.reply_usage_receipts.borrow().len(), 2);
        assert!(ctx.writable.lock().unwrap().is_none());
    });
}

#[test]
fn live_tool_lifecycle_keeps_identity_order_and_one_final_boundary() {
    with_ask_context(|ctx| {
        let worker = Arc::new(std::sync::Mutex::new(
            trogonai_harness_agent::worker_runtime::WorkerRuntime::new(),
        ));
        ctx.live_permission_worker = Some(Arc::clone(&worker));
        let id = ToolLifecycleId::new(TurnId::new(7), ToolCallId::new("progress-owned-call").unwrap());
        let events = [
            ToolLifecycleEvent::AuthoritativeStarted(trogonai_harness_types::StartedTool {
                id: id.clone(),
                presentation_group: None,
                reconciles: None,
                tool_name: ToolName::new("mcp_docs_search").unwrap(),
                activity_kind: trogonai_harness_types::ToolActivityKind::List,
                arguments_json: Some("{}".to_owned()),
                place_after_current_transcript: false,
                resolved_display_target: None,
            }),
            ToolLifecycleEvent::Progress {
                id: id.clone(),
                text: "Indexing in flight".to_owned(),
            },
            ToolLifecycleEvent::Terminal(trogonai_harness_types::FinishedTool {
                id: id.clone(),
                outcome: trogonai_harness_types::ToolOutcome::new(
                    trogonai_harness_types::ToolOutcomeKind::Completed,
                    "Done",
                ),
                result: None,
                result_memory: None,
                command_artifact_handle: None,
            }),
        ];
        for event in events.iter().cloned() {
            ctx.push(event).unwrap();
        }
        ctx.push(ToolLifecycleEvent::TurnFinished(trogonai_harness_types::TurnFinished {
            turn: id.turn,
            outcome: TurnPresentationOutcome::Completed,
        }))
        .unwrap();
        ctx.finalize_turn(id.turn, TurnPresentationOutcome::Completed, None);
        let actual: Vec<_> = worker
            .lock()
            .unwrap()
            .take_events()
            .into_iter()
            .filter_map(|event| match event {
                trogonai_harness_agent::worker_event::WorkerEvent::ToolLifecycle(event) => Some(*event),
                _ => None,
            })
            .collect();
        assert_eq!(&actual[..3], &events);
        assert_eq!(actual.len(), 4, "one final boundary follows this exact call's events");
        assert!(matches!(actual[3], ToolLifecycleEvent::TurnFinished(_)));
    });
}

#[test]
fn native_finalization_preserves_a_paused_recovery_without_a_finished_prompt() {
    with_ask_context(|ctx| {
        let worker = Arc::new(std::sync::Mutex::new(
            trogonai_harness_agent::worker_runtime::WorkerRuntime::new(),
        ));
        ctx.live_permission_worker = Some(Arc::clone(&worker));
        *ctx.last_recovery_status.borrow_mut() = Some(RouteRecoveryStatus::new(
            RouteRecoveryKind::TerminalProviderError(trogonai_harness_types::recovery::PausedRecovery {
                attempt: trogonai_harness_types::recovery::Attempt::new(1, 10),
                cause: trogonai_harness_types::recovery::ModelRecoveryCause::NetworkInterrupted,
                action: Some(trogonai_harness_types::recovery::ModelRecoveryAction::Paused),
                diagnostic: None,
            }),
        ));
        ctx.finalize_turn(TurnId::new(1), TurnPresentationOutcome::Completed, None);
        let events = worker.lock().unwrap().take_events();
        assert!(
            matches!(events.as_slice(), [trogonai_harness_agent::worker_event::WorkerEvent::ToolLifecycle(event)] if **event == ToolLifecycleEvent::TurnFinished(trogonai_harness_types::TurnFinished { turn: TurnId::new(1), outcome: TurnPresentationOutcome::Paused }))
        );
    });
}

#[test]
fn native_finalization_delivers_outcomes_without_a_finished_prompt() {
    with_ask_context(|ctx| {
        let worker = Arc::new(std::sync::Mutex::new(
            trogonai_harness_agent::worker_runtime::WorkerRuntime::new(),
        ));
        ctx.live_permission_worker = Some(Arc::clone(&worker));
        for (index, outcome) in [
            TurnPresentationOutcome::Completed,
            TurnPresentationOutcome::Failed,
            TurnPresentationOutcome::Paused,
            TurnPresentationOutcome::Interrupted,
        ]
        .into_iter()
        .enumerate()
        {
            let turn = TurnId::new(index as u64 + 1);
            futures_executor::block_on(TurnClosing::finalize_turn(ctx, turn, outcome, None)).unwrap();
            let events = worker.lock().unwrap().take_events();
            assert!(
                matches!(events.as_slice(), [trogonai_harness_agent::worker_event::WorkerEvent::ToolLifecycle(event)] if **event == ToolLifecycleEvent::TurnFinished(trogonai_harness_types::TurnFinished { turn, outcome }))
            );
        }
    });
}

fn install_linear(
    ctx: &crate::ask::run::AskContext<'_, trogonai_harness_host::memory::OfflineTransport>,
    asking_for_credentials: bool,
) {
    let mut runtime = trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime::new(
        trogonai_harness_mcp::elicitation::Capabilities::default(),
    );
    runtime.discovery = trogonai_harness_mcp::server_runtime::catalog::DiscoveryState::Complete;
    let mut linear = trogonai_harness_mcp::server_runtime::server::McpServer::configured(
        trogonai_harness_mcp::contract::ServerConfig {
            name: "linear".to_owned(),
            transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
            command: Some("server".to_owned()),
            enabled: true,
            ..trogonai_harness_mcp::contract::ServerConfig::default()
        },
    );
    linear.state = trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed;
    if asking_for_credentials {
        linear.pending_auth_challenge = Some(Default::default());
    }
    runtime.servers.push(linear);
    *ctx.mcp.lock().unwrap() = Some(runtime);
}

fn fixed_context(
    ctx: &crate::ask::run::AskContext<'_, trogonai_harness_host::memory::OfflineTransport>,
) -> Vec<String> {
    let mut messages = Vec::new();
    block_on(SurfaceContext::append_fixed(ctx, &mut messages));
    messages
        .iter()
        .filter_map(|message| message.content().map(str::to_owned))
        .collect()
}

#[test]
fn a_later_turn_is_told_once_that_a_server_changed_availability() {
    let shared =
        std::sync::Arc::<std::sync::Mutex<trogonai_harness_mcp::model_catalog::AvailabilityBaseline>>::default();
    let change = "MCP server availability changed since earlier in this session";
    with_ask_context(|ctx| {
        ctx.mcp_availability = std::sync::Arc::clone(&shared);
        install_linear(ctx, true);
        let first = fixed_context(ctx);
        assert!(first.iter().any(|text| text.contains("<mcp_servers>")));
        assert!(
            !first.iter().any(|text| text.contains(change)),
            "the first catalog of a session is quiet: {first:?}"
        );
    });
    with_ask_context(|ctx| {
        ctx.mcp_availability = std::sync::Arc::clone(&shared);
        install_linear(ctx, false);
        let second = fixed_context(ctx);
        let notice = second
            .iter()
            .find(|text| text.contains(change))
            .unwrap_or_else(|| panic!("the change is reported to the next turn: {second:?}"));
        assert!(notice.contains("linear: authentication_required -> failed"), "{notice}");
        let third = fixed_context(ctx);
        assert!(!third.iter().any(|text| text.contains(change)), "{third:?}");
    });
}

#[test]
fn a_question_call_previews_its_first_question() {
    let call = a_call(
        "ask_user_question",
        r#"{"questions":[{"question":"  which port? \n"}]}"#,
    );
    assert_eq!(question_text_for_ask_call(&call).as_deref(), Some("which port?"));
}

#[test]
fn a_call_to_any_other_tool_has_no_preview() {
    let call = a_call("read_file", r#"{"questions":[{"question":"ignored"}]}"#);
    assert_eq!(question_text_for_ask_call(&call), None);
}

#[test]
fn malformed_arguments_have_no_preview() {
    let call = a_call("ask_user_question", "not json");
    assert_eq!(question_text_for_ask_call(&call), None);
}

#[test]
fn no_questions_has_no_preview() {
    let call = a_call("ask_user_question", r#"{"questions":[]}"#);
    assert_eq!(question_text_for_ask_call(&call), None);
}

#[test]
fn a_blank_question_has_no_preview() {
    let call = a_call("ask_user_question", r#"{"questions":[{"question":"   "}]}"#);
    assert_eq!(question_text_for_ask_call(&call), None);
}

#[test]
fn a_long_question_is_cut_to_the_byte_limit_on_a_character_boundary() {
    let long_question = "e\u{301}".repeat(200);
    let call = a_call(
        "ask_user_question",
        &format!(r#"{{"questions":[{{"question":"{long_question}"}}]}}"#),
    );
    let preview = question_text_for_ask_call(&call).expect("some preview");
    assert!(preview.len() <= MAX_QUESTION_TEXT_BYTES);
    assert!(preview.is_char_boundary(preview.len()));
}

#[test]
fn format_tool_execution_error_delegates_to_the_shared_failure_body() {
    let tool_name = ToolName::new("write_file").expect("valid tool name");
    let error = ToolRunError::Failed("not found".to_owned());
    assert_eq!(
        format_tool_execution_error(&tool_name, &error),
        tool_execution_failure_body(&tool_name, &error)
    );
}

#[test]
fn no_secondary_file_surface_takes_neither_surface() {
    let report = block_on(NoSecondaryFileSurface.publish(&a_committed_write()));
    assert_eq!(report.diff, SecondarySinkOutcome::Skipped);
    assert_eq!(report.tracker, SecondarySinkOutcome::Skipped);
}

#[test]
fn no_command_completion_signal_always_succeeds() {
    let lifecycle = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("q-call").expect("valid call id"));
    assert_eq!(block_on(NoCommandCompletionSignal.complete(lifecycle)), Ok(()));
}

#[test]
fn ask_runs_alone_takes_neither_call() {
    let grant = SessionGrant::new("write_file", "/tmp/workspace/note.txt");
    block_on(AskRunsAlone.retain(&grant));
    block_on(AskRunsAlone.announce(&grant));
}

#[test]
fn a_boundary_after_two_or_more_newlines_needs_nothing_more() {
    assert_eq!("", raw_boundary_separator(2));
    assert_eq!("", raw_boundary_separator(3));
}

#[test]
fn a_boundary_after_one_newline_needs_one_more() {
    assert_eq!("\n", raw_boundary_separator(1));
}

#[test]
fn a_boundary_after_no_newline_needs_a_full_blank_line() {
    assert_eq!("\n\n", raw_boundary_separator(0));
}

#[test]
fn text_that_is_not_all_newlines_resets_the_trailing_count_to_its_own_run() {
    assert_eq!(0, raw_trailing_newlines_after(2, "hello"));
    assert_eq!(1, raw_trailing_newlines_after(0, "hello\n"));
    assert_eq!(2, raw_trailing_newlines_after(0, "hello\n\n\n"));
}

#[test]
fn text_that_is_all_newlines_adds_to_what_was_already_pending() {
    assert_eq!(1, raw_trailing_newlines_after(0, "\n"));
    assert_eq!(2, raw_trailing_newlines_after(1, "\n"));
    assert_eq!(2, raw_trailing_newlines_after(2, "\n\n"));
}

#[test]
fn empty_text_leaves_the_trailing_count_untouched() {
    assert_eq!(1, raw_trailing_newlines_after(1, ""));
}

fn recorded_after_one_answer(
    source: trogonai_harness_types::config::CredentialSource,
) -> (
    Arc<trogonai_harness_host::private_state::memory::MemoryPrivateDir>,
    Option<Vec<trogonai_harness_types::GenerationRecord>>,
) {
    let home = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let records = with_ask_context(|ctx| {
        let ledger: Arc<dyn trogonai_harness_usage::local::Ledger> =
            Arc::new(trogonai_harness_usage_ledger::local::SignInLedger::new(
                trogonai_harness_host::PrivateStore::new(
                    Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>
                ),
                Arc::clone(&ctx.clock),
                Arc::clone(&ctx.timer),
                Arc::clone(&ctx.entropy),
            ));
        ctx.deps.usage_ledger = Some(Arc::clone(&ledger));
        ctx.credential_source = Some(source);
        ctx.provider = trogonai_harness_types::ProviderId::Gateway;
        ctx.model = "acme/model-1".to_owned();
        block_on(ctx.report_reasoning_usage(
            ReportedUsage {
                input: Some(40),
                output: Some(12),
            },
            Some(4),
        ));
        let sign_in = trogonai_harness_usage::local::LocalSignIn::of(source, ctx.provider)?;
        Some(
            block_on(ledger.read(&sign_in, &trogonai_harness_host::CancelToken::new()))
                .expect("the local record reads")
                .completions,
        )
    });
    (home, records)
}

#[test]
fn an_answer_from_a_provider_without_usage_reports_is_recorded_locally() {
    for source in [
        trogonai_harness_types::config::CredentialSource::Configured,
        trogonai_harness_types::config::CredentialSource::HostManaged,
        trogonai_harness_types::config::CredentialSource::VercelOidcToken,
    ] {
        let (_home, records) = recorded_after_one_answer(source);
        let records = records.expect("the sign-in falls back to the local record");

        assert_eq!(records.len(), 1, "{source:?}");
        assert_eq!(records[0].model.as_str(), "acme/model-1");
        assert_eq!(records[0].tokens.prompt(), 40);
        assert_eq!(records[0].tokens.output(), 12);
        assert_eq!(records[0].tokens.reasoning(), Some(4));
    }
}

#[test]
fn an_answer_from_a_provider_with_usage_reports_never_touches_the_local_record() {
    for source in [
        trogonai_harness_types::config::CredentialSource::TrogonaiLogin,
        trogonai_harness_types::config::CredentialSource::StoredKey,
        trogonai_harness_types::config::CredentialSource::AiGatewayApiKey,
        trogonai_harness_types::config::CredentialSource::ChatgptSubscription,
        trogonai_harness_types::config::CredentialSource::GrokSubscription,
    ] {
        let (home, records) = recorded_after_one_answer(source);

        assert_eq!(records, None);
        assert!(
            home.dir(".trogonai-agent").is_none(),
            "{source:?} wrote under ~/.trogonai-agent"
        );
    }
}

/// Sleeps until the test wakes it, so silence is a clock movement rather than a wait.
struct WakeTimer(trogonai_harness_host::CancelToken);

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for WakeTimer {
    async fn sleep(&self, _: std::time::Duration) {
        self.0.cancelled().await;
    }
}

fn provider_request() -> trogonai_harness_contracts::provider::ProviderRequest {
    trogonai_harness_contracts::provider::ProviderRequest {
        model: trogonai_harness_types::ModelId::new("model").expect("model"),
        messages: vec![trogonai_harness_types::Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: trogonai_harness_contracts::provider::ToolChoice::Auto,
        options: trogonai_harness_contracts::provider::RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

fn is_stalled(error: &trogonai_harness_contracts::provider::ProviderError) -> bool {
    matches!(
        error,
        trogonai_harness_contracts::provider::ProviderError::Transport {
            failure: trogonai_harness_contracts::provider::NetworkFailure {
                cause: trogonai_harness_contracts::provider::NetworkFailureCause::StreamStalled,
                delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
            },
            ..
        }
    )
}

#[test]
fn the_default_gateway_route_ends_a_silent_stream_after_ten_minutes() {
    let transport =
        SharedScriptedTransport::new(ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body()));
    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: crate::ask::run::ProcessQueuedPromptFn<SharedScriptedTransport> =
        std::rc::Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(async { Ok(()) })
                as std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<(), crate::ask::run::ProcessQueuedPromptError>>>,
                >
        });
    let deps = test_prompt_run_deps_scripted(transport, process);
    let mut ctx = crate::ask::run::AskContext::new(cfg, deps, std::path::PathBuf::from("/w"));
    ctx.api_key = "rust-fixture-key".to_owned();
    ctx.provider = trogonai_harness_types::ProviderId::Gateway;
    let clock = FixedClock::new();
    let wake = trogonai_harness_host::CancelToken::new();
    ctx.clock = std::sync::Arc::new(clock.clone());
    ctx.timer = std::sync::Arc::new(WakeTimer(wake.clone()));

    let provider = TurnProviders::serving(&ctx);
    let mut events = block_on(provider.stream(provider_request())).expect("the head is accepted");
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(
        Pin::new(&mut events).poll_next(&mut context).is_pending(),
        "silence inside the window keeps the stream open"
    );

    clock.advance(trogonai_harness_gateway::AGENT_STREAM_STALL_TIMEOUT);
    wake.cancel();
    let polled = Pin::new(&mut events).poll_next(&mut context);
    let Poll::Ready(Some(Err(error))) = polled else {
        panic!("a silent gateway stream must end once ten minutes pass, got {polled:?}");
    };
    assert!(
        is_stalled(&error),
        "the default gateway route reports a stall, got {error:?}"
    );
}

#[test]
fn a_tool_s_own_model_spend_counts_toward_the_turn() {
    with_ask_context(|ctx| {
        block_on(ctx.report_provider_usage(trogonai_harness_types::ProviderUsage {
            input_tokens: Some(10),
            output_tokens: Some(25),
            ..trogonai_harness_types::ProviderUsage::default()
        }));
        ctx.record(
            &trogonai_harness_types::ToolName::new("web_search").expect("a tool name"),
            &trogonai_harness_types::ToolUsage {
                input_tokens: 40,
                output_tokens: 12,
                web_search_requests: 1,
            },
        );
        let usage = ctx.turn_usage.get();
        assert_eq!((usage.input_tokens, usage.output_tokens), (Some(50), Some(37)));
    });
}

fn a_tracked_session_tracker() -> (
    std::sync::Arc<futures_util::lock::Mutex<trogonai_harness_workspace::ChangeTracker>>,
    std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    (
        std::sync::Arc::new(futures_util::lock::Mutex::new(
            trogonai_harness_workspace::ChangeTracker::new(),
        )),
        std::sync::Arc::new(std::sync::atomic::AtomicU64::new(3)),
    )
}

#[test]
fn a_turn_whose_session_was_replaced_records_nothing_on_the_next_sessions_tracker() {
    with_ask_context(|ctx| {
        let (tracker, publication) = a_tracked_session_tracker();
        ctx.tracker = Some(crate::ask::run::TurnChangeTracker::new(
            std::sync::Arc::clone(&tracker),
            std::sync::Arc::clone(&publication),
            3,
        ));
        let report = block_on(CommittedFilePublisher::publish(&*ctx, &a_committed_write()));
        assert_eq!(report.tracker, SecondarySinkOutcome::Published);
        assert_eq!(block_on(tracker.lock()).len(), 1, "the turn's own session records it");

        // A fresh session replaced the one this turn started in, and cleared its history.
        publication.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        block_on(tracker.lock()).clear();

        let report = block_on(CommittedFilePublisher::publish(&*ctx, &a_committed_write()));
        assert_eq!(report.tracker, SecondarySinkOutcome::Skipped);
        assert!(
            block_on(tracker.lock()).is_empty(),
            "an old turn's change is not undoable from the new session"
        );
    });
}

fn a_committed_write_of(previous: &str, written: &str) -> CommittedFileHandoff {
    let mut handoff = a_committed_write();
    handoff.tracker.raw_path = "/w/note.txt".to_owned();
    handoff.tracker.previous_content = Some(previous.to_owned());
    handoff.tracker.committed_content = trogonai_harness_types::ContentHash::of(written.as_bytes());
    handoff
}

#[test]
fn two_writes_to_one_path_published_after_both_committed_are_each_undone() {
    with_ask_context(|ctx| {
        // A program wrote the file twice, and both commits are published only once it ends.
        let files = trogonai_harness_host::memory::MemoryFileSystem::new().with_file("/w/note.txt", "second");
        ctx.files = std::sync::Arc::new(files.clone());
        let (tracker, publication) = a_tracked_session_tracker();
        ctx.tracker = Some(crate::ask::run::TurnChangeTracker::new(
            std::sync::Arc::clone(&tracker),
            publication,
            3,
        ));
        block_on(CommittedFilePublisher::publish(
            &*ctx,
            &a_committed_write_of("original", "first"),
        ));
        block_on(CommittedFilePublisher::publish(
            &*ctx,
            &a_committed_write_of("first", "second"),
        ));

        let mut tracker = block_on(tracker.lock());
        block_on(tracker.undo_last(&files)).expect("the second write is undone");
        block_on(tracker.undo_last(&files)).expect("the first write is undone");
        assert_eq!(files.snapshot("/w/note.txt").as_deref(), Some("original"));
    });
}
